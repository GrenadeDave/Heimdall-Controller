using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Globalization;
using System.IO;
using System.Reflection;
using System.Runtime.CompilerServices;
using System.Text;
using Sandbox.Definitions;
using Sandbox.Game;
using Sandbox.Game.Entities;
using Sandbox.Game.EntityComponents;
using Sandbox.Game.World;
using VRage;
using VRage.Game;
using VRage.Game.Components;
using VRage.Game.Entity;
using VRage.Game.ObjectBuilders.ComponentSystem;
using VRage.ObjectBuilders;
using VRage.Utils;

namespace Heimdall.Native.Backup
{
    /// <summary>
    /// Block refresh on spawn (L2-12), the engine side. RefreshPlanner.cs holds the rules.
    ///
    /// Every grid that enters the world goes through MyCubeGrid.Init(MyObjectBuilder_EntityBase):
    /// world load, prefabs (Keen encounters, cargo ships, respawn ships), MES spawns,
    /// pastes, Heimdall transfers and L2 restores. A prefix there rewrites the grid's
    /// object builder before any block is created. Projector welds build one block
    /// from the projected builder through MyCubeGrid.BuildBlockRequestInternal; a second
    /// prefix refreshes that builder.
    ///
    /// Where a grid came from (the per-source log and switches): a caller may tag the
    /// builder ("heimdall.refresh.tag.v1", AppDomain data slot, BCL types only), L2's
    /// restore does; otherwise the call stack names it (MES, Keen's prefab manager,
    /// projector, paste), then IsNpcSpawnedGrid, else "other". While the session is
    /// still loading it is "world-load", which is off by default: grids already in the
    /// world are fixed by the sweep (preview first), not silently at load.
    ///
    /// The hook never throws into Keen and never deletes an item.
    /// </summary>
    internal static class BlockRefresh
    {
        internal const string TagSlot = "heimdall.refresh.tag.v1";
        internal const string ApplySlot = "heimdall.refresh.apply.v1";

        /// <summary>L7's Fix ship: Action&lt;object[]&gt; of MyObjectBuilder_CubeGrid, after remap,
        /// before re-add. It tags them "fix-ship"; the MyCubeGrid.Init hook then refreshes
        /// them as they are created (capacity only by default: swaps skip fix-ship).</summary>
        internal const string FixShipSlot = "heimdall.backup.v1.refresh";
        private const int RecentCap = 200;
        private const int DetailCap = 40;

        private static readonly object Gate = new object();
        private static volatile RefreshPlanner.Settings _settings = new RefreshPlanner.Settings();
        private static volatile List<RefreshPlanner.SwapRule> _swaps = new List<RefreshPlanner.SwapRule>();
        private static string _root;
        private static Action<string, string[]> _log;
        private static readonly ConditionalWeakTable<MyObjectBuilder_CubeGrid, string> Tags = new ConditionalWeakTable<MyObjectBuilder_CubeGrid, string>();
        private static readonly Dictionary<string, long[]> Counters = new Dictionary<string, long[]>(StringComparer.Ordinal);
        private static readonly LinkedList<Dictionary<string, object>> Recent = new LinkedList<Dictionary<string, object>>();
        private static readonly Dictionary<Type, FieldInfo[]> LegacyFields = new Dictionary<Type, FieldInfo[]>();
        private static string _patch = "not-installed";
        private static long _errors;
        private static string _lastError;

        // counters per source: seen, refreshed (a change made or, in preview, found), overfill, swaps, unknown definitions
        private const int Seen = 0, Fixed = 1, Overfills = 2, Swapped = 3, Unknown = 4, Skipped = 5;

        internal static string PatchState
        {
            get { return _patch; }
        }

        internal static string SettingsPath
        {
            get { return _root == null ? null : Path.Combine(_root, "refresh", "settings.json"); }
        }

        internal static string LogPath
        {
            get { return _root == null ? null : Path.Combine(_root, "refresh", "fixes.jsonl"); }
        }

        internal static RefreshPlanner.Settings Current
        {
            get { return _settings; }
        }

        /// <summary>Plugin Init: settings from disk, the AppDomain slots, the two patches.</summary>
        internal static void Start(string root, Action<string, string[]> log)
        {
            _root = root;
            _log = log;
            try
            {
                Directory.CreateDirectory(Path.Combine(root, "refresh"));
                if (File.Exists(SettingsPath))
                {
                    var refused = new List<string>();
                    Install(RefreshPlanner.Settings.From(Vault.ReadJson(SettingsPath), refused), null);
                }
            }
            catch (Exception error)
            {
                Note("settings-unreadable", error);
            }

            AppDomain.CurrentDomain.SetData(TagSlot, new Action<object, string>(Tag));
            AppDomain.CurrentDomain.SetData(ApplySlot, new Func<object, string, IDictionary<string, object>>(RefreshNow));
            // L7-02 (Fix ship): the panel passes its remapped builders before re-adding them.
            AppDomain.CurrentDomain.SetData(FixShipSlot, new Action<object[]>(delegate (object[] builders)
            {
                if (builders == null) return;
                foreach (object b in builders) Tag(b, "fix-ship");
            }));
            try
            {
                _patch = RefreshPatchInstaller.Install();
            }
            catch (Exception error)
            {
                // 0Harmony.dll missing beside the plugin: the rest of Backup still works.
                _patch = "refused:" + BackupPlugin.Describe(error);
            }

            Log("refresh-start", "patch", _patch, "enabled", _settings.Enabled ? "true" : "false", "mode", _settings.Mode);
        }

        /// <summary>New settings (from a configure job or the file). Swaps are rechecked here.</summary>
        internal static List<Dictionary<string, object>> Install(RefreshPlanner.Settings settings, Dictionary<string, RefreshPlanner.BlockInfo> catalog)
        {
            if (catalog == null) catalog = Catalog(null);
            List<RefreshPlanner.SwapRule> accepted;
            List<Dictionary<string, object>> verdicts = RefreshPlanner.CheckSwaps(settings.Swaps, catalog, out accepted);
            _swaps = accepted;
            _settings = settings;
            return verdicts;
        }

        /// <summary>The source a caller (L1 transfer, L7 Fix ship) gives a builder before it adds it.</summary>
        internal static void Tag(object builder, string source)
        {
            var grid = builder as MyObjectBuilder_CubeGrid;
            if (grid == null || source == null) return;
            if (Array.IndexOf(RefreshPlanner.Sources, source) < 0) source = "other";
            lock (Gate)
            {
                Tags.Remove(grid);
                Tags.Add(grid, source);
            }
        }

        /// <summary>Refresh a builder now (for a caller that builds grids its own way).</summary>
        internal static IDictionary<string, object> RefreshNow(object builder, string source)
        {
            var grid = builder as MyObjectBuilder_CubeGrid;
            if (grid == null) return new Dictionary<string, object> { { "outcome", "not-a-grid" } };
            if (Array.IndexOf(RefreshPlanner.Sources, source ?? string.Empty) < 0) source = "other";
            RefreshPlanner.Settings s = _settings;
            // The caller adds this builder next, so the MyCubeGrid.Init hook sees it again:
            // keep its source (an untagged pass would count as "other", where swaps apply).
            Tag(grid, source);
            if (!s.Watches(source)) return new Dictionary<string, object> { { "outcome", "off" }, { "source", source } };
            Dictionary<string, object> row = RefreshGrid(grid, source, s.Applies, s, _swaps);
            Record(source, row);
            return row;
        }

        // ------------------------------------------------------------------
        // The hook (any thread: parallel spawns init grids on a worker)
        // ------------------------------------------------------------------

        internal static void OnGridInit(MyObjectBuilder_EntityBase builder)
        {
            try
            {
                var grid = builder as MyObjectBuilder_CubeGrid;
                RefreshPlanner.Settings s = _settings;
                if (grid == null || !s.Enabled) return;
                string source = SourceOf(grid);
                if (source == RefreshPlanner.HologramSource)
                {
                    // L2-21: a projector's hologram is never refreshed (counted, nothing else).
                    Count(source, Skipped, 1);
                    return;
                }

                if (!s.Watches(source))
                {
                    Count(source, Skipped, 1);
                    return;
                }

                Dictionary<string, object> row = RefreshGrid(grid, source, s.Applies, s, _swaps);
                Record(source, row);
            }
            catch (Exception error)
            {
                Note("hook-error", error);
            }
        }

        internal static void OnBuildBlock(MyObjectBuilder_CubeBlock block, bool isProjection, MyCubeGrid grid)
        {
            try
            {
                RefreshPlanner.Settings s = _settings;
                if (block == null || !s.Enabled) return;
                string source = isProjection ? "projector" : "other";
                if (!s.Watches(source)) return;
                float gridSize = grid != null ? grid.GridSize : 2.5f;
                var tally = new Tally();
                RefreshBlock(block, gridSize, source, s.Applies, s, _swaps, tally);
                if (tally.Changes == 0 && tally.Overfills == 0 && tally.Swaps == 0) return;
                var row = tally.Row(source, s.Applies);
                row["grid"] = grid != null ? BackupRunner.Id(grid.EntityId) : null;
                row["gridName"] = grid != null ? grid.DisplayName : null;
                row["blocks"] = 1;
                Record(source, row);
            }
            catch (Exception error)
            {
                Note("hook-error", error);
            }
        }

        private static string SourceOf(MyObjectBuilder_CubeGrid grid)
        {
            string tagged;
            lock (Gate)
            {
                if (Tags.TryGetValue(grid, out tagged))
                {
                    Tags.Remove(grid);
                    return tagged;
                }
            }

            // L2-21: the stack first, so a projector's hologram made while the world loads is
            // still recognised (Green Station's projector builds its hologram at load).
            string fromStack = FromStack();
            if (fromStack == RefreshPlanner.HologramSource) return fromStack;
            if (MySession.Static == null || !MySession.Static.Ready) return "world-load";
            if (fromStack != null) return fromStack;
            return grid.IsNpcSpawnedGrid ? "npc" : "other";
        }

        /// <summary>The first caller that names a source, by priority.</summary>
        private static string FromStack()
        {
            bool mes = false, encounter = false, cargo = false, respawn = false, projector = false, paste = false, transfer = false, prefab = false, restore = false;
            StackFrame[] frames = new StackTrace(2, false).GetFrames();
            if (frames == null) return null;
            var names = new List<string>(frames.Length);
            foreach (StackFrame frame in frames)
            {
                MethodBase m = frame.GetMethod();
                if (m != null && m.DeclaringType != null) names.Add((m.DeclaringType.FullName ?? m.DeclaringType.Name) + "." + m.Name);
            }

            if (RefreshPlanner.IsHologramCreation(names)) return RefreshPlanner.HologramSource;
            foreach (StackFrame frame in frames)
            {
                MethodBase method = frame.GetMethod();
                Type type = method == null ? null : method.DeclaringType;
                if (type == null) continue;
                string name = type.FullName ?? type.Name;
                string assembly = type.Assembly.GetName().Name ?? string.Empty;
                if (assembly.IndexOf("ModularEncounters", StringComparison.OrdinalIgnoreCase) >= 0 || name.IndexOf("ModularEncounters", StringComparison.Ordinal) >= 0) mes = true;
                if (name.IndexOf("EncounterGenerator", StringComparison.Ordinal) >= 0 || name.IndexOf("MyGlobalEncounters", StringComparison.Ordinal) >= 0) encounter = true;
                if (name.IndexOf("NeutralShipSpawner", StringComparison.Ordinal) >= 0 || name.IndexOf("CargoShip", StringComparison.Ordinal) >= 0) cargo = true;
                if (name.IndexOf("RespawnComponent", StringComparison.Ordinal) >= 0) respawn = true;
                if (name.IndexOf("MyProjector", StringComparison.Ordinal) >= 0) projector = true;
                if (name.IndexOf("Clipboard", StringComparison.Ordinal) >= 0 || name.IndexOf("Paste", StringComparison.Ordinal) >= 0) paste = true;
                if (assembly == "Heimdall.Native.Destination" || assembly == "Heimdall.Native.Fence") transfer = true;
                if (assembly == "Heimdall.Native.Backup" && name.IndexOf("BlockRefresh", StringComparison.Ordinal) < 0 && name.IndexOf("RefreshPatch", StringComparison.Ordinal) < 0) restore = true;
                if (name.IndexOf("MyPrefabManager", StringComparison.Ordinal) >= 0) prefab = true;
            }

            if (mes) return "mes";
            if (encounter) return "encounter";
            if (cargo) return "cargo-ship";
            if (respawn) return "respawn-ship";
            if (projector) return "projector";
            if (paste) return "paste";
            if (transfer) return "transfer";
            if (restore) return "restore";
            if (prefab) return "prefab";
            return null;
        }

        // ------------------------------------------------------------------
        // One grid builder
        // ------------------------------------------------------------------

        private sealed class Tally
        {
            public int Inventories, Changes, Overfills, Swaps, Unknown;
            public readonly List<object> Details = new List<object>();

            public Dictionary<string, object> Row(string source, bool applied)
            {
                return new Dictionary<string, object>
                {
                    { "schema", RefreshPlanner.FixSchema }, { "unixMs", NowMs() }, { "source", source }, { "mode", applied ? "apply" : "preview" },
                    { "inventoriesChecked", Inventories }, { "inventoriesFixed", Changes }, { "overfills", Overfills }, { "swaps", Swaps },
                    { "definitionUnknown", Unknown }, { "details", Details },
                };
            }
        }

        /// <summary>Refresh (or, in preview, only decide) every block of one grid builder.</summary>
        internal static Dictionary<string, object> RefreshGrid(MyObjectBuilder_CubeGrid grid, string source, bool apply, RefreshPlanner.Settings s, List<RefreshPlanner.SwapRule> swaps)
        {
            var tally = new Tally();
            float gridSize = MyDefinitionManager.Static.GetCubeSize(grid.GridSizeEnum);
            if (grid.CubeBlocks != null)
            {
                foreach (MyObjectBuilder_CubeBlock block in grid.CubeBlocks) RefreshBlock(block, gridSize, source, apply, s, swaps, tally);
            }

            Dictionary<string, object> row = tally.Row(source, apply);
            row["grid"] = BackupRunner.Id(grid.EntityId);
            row["gridName"] = grid.DisplayName;
            row["blocks"] = grid.CubeBlocks == null ? 0 : grid.CubeBlocks.Count;
            return row;
        }

        private static void RefreshBlock(MyObjectBuilder_CubeBlock block, float gridSize, string source, bool apply, RefreshPlanner.Settings s, List<RefreshPlanner.SwapRule> swaps, Tally tally)
        {
            if (block == null) return;
            MyDefinitionId id = block.GetId();
            string blockId = BlockId(id);
            RefreshPlanner.SwapRule rule = RefreshPlanner.SwapFor(swaps, blockId, source);
            if (rule != null)
            {
                string toSubtype = rule.To.Substring(rule.To.IndexOf('/') + 1);
                tally.Swaps++;
                if (tally.Details.Count < DetailCap)
                {
                    tally.Details.Add(new Dictionary<string, object> { { "block", blockId }, { "at", Cell(block) }, { "swap", rule.To } });
                }

                MyDefinitionId target = new MyDefinitionId(id.TypeId, toSubtype);
                if (apply) block.SubtypeName = toSubtype;
                id = target;
            }

            if (!s.RefreshInventories) return;
            MyCubeBlockDefinition definition;
            if (!MyDefinitionManager.Static.TryGetCubeBlockDefinition(id, out definition) || definition == null) return;
            List<MyObjectBuilder_Inventory> inventories = Inventories(block);
            if (inventories.Count == 0) return;
            double multiplier = MySession.Static != null ? MySession.Static.BlocksInventorySizeMultiplier : 1.0;
            for (int i = 0; i < inventories.Count; i++)
            {
                MyObjectBuilder_Inventory inventory = inventories[i];
                tally.Inventories++;
                RefreshPlanner.Capacity capacity = DefinitionCapacity(definition, block, gridSize);
                if (capacity == null)
                {
                    tally.Unknown++;
                    continue;
                }

                RefreshPlanner.InventoryDecision decision = RefreshPlanner.DecideInventory(
                    inventory.Volume.HasValue ? (double?)(double)inventory.Volume.Value : null,
                    inventory.Mass.HasValue ? (double?)(double)inventory.Mass.Value : null,
                    inventory.MaxItemCount.HasValue ? (long?)inventory.MaxItemCount.Value : null,
                    capacity, ContentOf(inventory), multiplier);
                if (decision.Changes.Count == 0) continue;
                if (decision.Changed) tally.Changes++;
                if (decision.Overfill) tally.Overfills++;
                if (apply)
                {
                    if (decision.NewVolume.HasValue) inventory.Volume = (MyFixedPoint)decision.NewVolume.Value;
                    if (decision.NewMass.HasValue) inventory.Mass = decision.NewMass.Value >= RefreshPlanner.Unlimited ? MyFixedPoint.MaxValue : (MyFixedPoint)decision.NewMass.Value;
                    if (decision.NewItems.HasValue) inventory.MaxItemCount = (int)Math.Min(int.MaxValue, decision.NewItems.Value);
                }

                if (tally.Details.Count < DetailCap)
                {
                    var changes = new List<object>();
                    foreach (RefreshPlanner.FieldChange c in decision.Changes) changes.Add(RefreshPlanner.ChangeRow(c));
                    tally.Details.Add(new Dictionary<string, object>
                    {
                        { "block", blockId }, { "at", Cell(block) }, { "inventory", i }, { "outcome", decision.Outcome }, { "changes", changes },
                        { "items", inventory.Items == null ? 0 : inventory.Items.Count },
                    });
                }
            }
        }

        /// <summary>A block's saved inventories in GetInventory(index) order: the component
        /// container (one inventory, or an aggregate of several), then legacy fields.</summary>
        internal static List<MyObjectBuilder_Inventory> Inventories(MyObjectBuilder_CubeBlock block)
        {
            var list = new List<MyObjectBuilder_Inventory>();
            var seen = new HashSet<object>();
            if (block.ComponentContainer != null && block.ComponentContainer.Components != null)
            {
                foreach (MyObjectBuilder_ComponentContainer.ComponentData data in block.ComponentContainer.Components)
                {
                    if (data != null) Collect(data.Component, list, seen);
                }
            }

            foreach (FieldInfo field in Legacy(block.GetType()))
            {
                var inventory = field.GetValue(block) as MyObjectBuilder_Inventory;
                if (inventory != null && seen.Add(inventory)) list.Add(inventory);
            }

            return list;
        }

        /// <summary>Lab: remove every saved inventory from a block builder (a "fresh weld").</summary>
        internal static void StripInventories(MyObjectBuilder_CubeBlock block)
        {
            if (block.ComponentContainer != null && block.ComponentContainer.Components != null)
            {
                block.ComponentContainer.Components.RemoveAll(delegate (MyObjectBuilder_ComponentContainer.ComponentData data)
                {
                    return data != null && (data.Component is MyObjectBuilder_Inventory || data.Component is MyObjectBuilder_InventoryAggregate);
                });

                // A welded block has no container builder at all, and only then does Keen
                // create the container definition's inventory component
                // (MyComponentContainerExtension.InitComponents: builder == null).
                if (block.ComponentContainer.Components.Count == 0) block.ComponentContainer = null;
            }

            foreach (FieldInfo field in Legacy(block.GetType())) field.SetValue(block, null);
        }

        private static void Collect(object component, List<MyObjectBuilder_Inventory> list, HashSet<object> seen)
        {
            var inventory = component as MyObjectBuilder_Inventory;
            if (inventory != null)
            {
                if (seen.Add(inventory)) list.Add(inventory);
                return;
            }

            var aggregate = component as MyObjectBuilder_InventoryAggregate;
            if (aggregate != null && aggregate.Inventories != null)
            {
                foreach (MyObjectBuilder_InventoryBase child in aggregate.Inventories) Collect(child, list, seen);
            }
        }

        private static FieldInfo[] Legacy(Type type)
        {
            lock (LegacyFields)
            {
                FieldInfo[] fields;
                if (LegacyFields.TryGetValue(type, out fields)) return fields;
                var found = new List<FieldInfo>();
                foreach (FieldInfo field in type.GetFields(BindingFlags.Instance | BindingFlags.Public))
                {
                    if (typeof(MyObjectBuilder_Inventory).IsAssignableFrom(field.FieldType)) found.Add(field);
                }

                fields = found.ToArray();
                LegacyFields[type] = fields;
                return fields;
            }
        }

        /// <summary>What the saved items take: volume, mass, and entries (non-stacking
        /// items count one each, as MyInventory.InitItems adds them). An item whose
        /// definition is unknown makes the contents unknown, so nothing is lowered.</summary>
        internal static RefreshPlanner.Content ContentOf(MyObjectBuilder_Inventory inventory)
        {
            var content = new RefreshPlanner.Content();
            if (inventory.Items == null) return content;
            foreach (MyObjectBuilder_InventoryItem item in inventory.Items)
            {
                if (item == null || item.PhysicalContent == null) continue;
                double amount = (double)item.Amount;
                if (amount <= 0) continue;
                MyPhysicalItemDefinition physical;
                if (!MyDefinitionManager.Static.TryGetPhysicalItemDefinition(item.PhysicalContent.GetId(), out physical) || physical == null)
                {
                    content.Volume = double.MaxValue;
                    content.Mass = double.MaxValue;
                    content.Entries = long.MaxValue / 2;
                    return content;
                }

                content.Volume += amount * physical.Volume;
                content.Mass += amount * physical.Mass;
                bool stacks = item.PhysicalContent.CanStack(item.PhysicalContent);
                content.Entries += stacks ? 1 : (long)Math.Ceiling(amount);
            }

            return content;
        }

        // ------------------------------------------------------------------
        // The definition's capacity, as each block's Init builds its inventory
        // (decompiled Sandbox.Game.dll; see reports/L2-12.md for the sources):
        //   container definition with an inventory component   Volume, Mass, MaxItemCount of MyInventoryComponentDefinition
        //   ship connector    BlockDefinition.Size * GridSize * 0.8, its volume
        //   drill             Size.X*Y*Z * cubeSide^3 * 0.5
        //   welder / grinder  Size.X*Y*Z * GridSize^3 * 0.5
        //   cockpit           1 m3 when HasInventory
        //   others            InventoryMaxVolume (production, gas tank, reactor, weapons),
        //                     else InventorySize.Volume (cargo, collector)
        // Mass and item count are unlimited except from a component definition.
        // ------------------------------------------------------------------

        internal static RefreshPlanner.Capacity DefinitionCapacity(MyCubeBlockDefinition definition, MyObjectBuilder_CubeBlock block, float gridSize)
        {
            MyContainerDefinition container;
            if (MyComponentContainerExtension.TryGetContainerDefinition(definition.Id.TypeId, definition.Id.SubtypeId, out container) && container != null && container.DefaultComponents != null)
            {
                foreach (MyContainerDefinition.DefaultComponent component in container.DefaultComponents)
                {
                    if (component.BuilderType != typeof(MyObjectBuilder_Inventory)) continue;
                    MyComponentDefinitionBase componentDefinition;
                    MyStringHash subtype = component.SubtypeId.HasValue ? component.SubtypeId.Value : definition.Id.SubtypeId;
                    if (MyComponentContainerExtension.TryGetComponentDefinition(component.BuilderType, subtype, out componentDefinition))
                    {
                        var inventory = componentDefinition as MyInventoryComponentDefinition;
                        if (inventory == null) return null;
                        return new RefreshPlanner.Capacity { Volume = inventory.Volume, Mass = inventory.Mass, Items = inventory.MaxItemCount };
                    }

                    // A component Keen creates without a definition has no fixed capacity.
                    return null;
                }
            }

            // The float arithmetic below is Keen's own (same operands, same order).
            string type = definition.Id.TypeId.ToString();
            if (type == "MyObjectBuilder_ShipConnector")
            {
                VRageMath.Vector3 edge = (VRageMath.Vector3)definition.Size * gridSize * 0.8f;
                return new RefreshPlanner.Capacity { Volume = edge.Volume };
            }

            if (type == "MyObjectBuilder_Drill")
            {
                float side = MyDefinitionManager.Static.GetCubeSize(definition.CubeSize);
                return new RefreshPlanner.Capacity { Volume = (float)(definition.Size.X * definition.Size.Y * definition.Size.Z) * side * side * side * 0.5f };
            }

            if (type == "MyObjectBuilder_ShipWelder" || type == "MyObjectBuilder_ShipGrinder")
            {
                return new RefreshPlanner.Capacity { Volume = (float)definition.Size.X * gridSize * (float)definition.Size.Y * gridSize * (float)definition.Size.Z * gridSize * 0.5f };
            }

            var cockpit = definition as MyCockpitDefinition;
            if (cockpit != null) return cockpit.HasInventory ? new RefreshPlanner.Capacity { Volume = 1.0 } : null;

            object maxVolume = Member(definition, "InventoryMaxVolume");
            if (maxVolume is float) return new RefreshPlanner.Capacity { Volume = (float)maxVolume };
            object inventorySize = Member(definition, "InventorySize");
            if (inventorySize is VRageMath.Vector3) return new RefreshPlanner.Capacity { Volume = ((VRageMath.Vector3)inventorySize).Volume };
            return null;
        }

        private static readonly Dictionary<string, MemberInfo> Members = new Dictionary<string, MemberInfo>(StringComparer.Ordinal);

        private static object Member(object target, string name)
        {
            Type type = target.GetType();
            string key = type.FullName + "." + name;
            MemberInfo member;
            lock (Members)
            {
                if (!Members.TryGetValue(key, out member))
                {
                    member = (MemberInfo)type.GetField(name, BindingFlags.Instance | BindingFlags.Public) ?? type.GetProperty(name, BindingFlags.Instance | BindingFlags.Public);
                    Members[key] = member;
                }
            }

            var field = member as FieldInfo;
            if (field != null) return field.GetValue(target);
            var property = member as PropertyInfo;
            if (property != null && property.GetIndexParameters().Length == 0) return property.GetValue(target, null);
            return null;
        }

        // ------------------------------------------------------------------
        // Live grids: the one-time sweep (preview, then apply on request)
        // ------------------------------------------------------------------

        private static readonly FieldInfo MaxVolumeField = typeof(MyInventory).GetField("m_maxVolume", BindingFlags.Instance | BindingFlags.NonPublic);
        private static readonly FieldInfo MaxMassField = typeof(MyInventory).GetField("m_maxMass", BindingFlags.Instance | BindingFlags.NonPublic);
        private static readonly FieldInfo MaxItemsField = typeof(MyInventory).GetField("m_maxItemCount", BindingFlags.Instance | BindingFlags.NonPublic);

        internal static bool CanSweep
        {
            get { return MaxVolumeField != null && MaxMassField != null && MaxItemsField != null; }
        }

        /// <summary>The raw (unmultiplied) capacity Keen holds for a live inventory.</summary>
        internal static void Raw(MyInventory inventory, out double volume, out double mass, out long items)
        {
            volume = (double)(MyFixedPoint)MaxVolumeField.GetValue(inventory);
            mass = (double)(MyFixedPoint)MaxMassField.GetValue(inventory);
            items = (int)MaxItemsField.GetValue(inventory);
            if (volume >= RefreshPlanner.Unlimited) volume = RefreshPlanner.Unlimited;
            if (mass >= RefreshPlanner.Unlimited) mass = RefreshPlanner.Unlimited;
        }

        /// <summary>
        /// One live grid: decide (and with <paramref name="apply"/>, set) each inventory's
        /// capacity. The live contents are what Keen holds now; nothing is ever lowered
        /// below them. The new capacity is saved with the world at the next save.
        /// </summary>
        internal static Dictionary<string, object> SweepGrid(MyCubeGrid grid, bool apply)
        {
            var tally = new Tally();
            double multiplier = MySession.Static != null ? MySession.Static.BlocksInventorySizeMultiplier : 1.0;
            foreach (MyCubeBlock block in grid.GetFatBlocks())
            {
                if (block == null || block.BlockDefinition == null || !block.HasInventory) continue;
                for (int i = 0; i < block.InventoryCount; i++)
                {
                    MyInventory inventory = block.GetInventory(i);
                    if (inventory == null) continue;
                    tally.Inventories++;
                    RefreshPlanner.Capacity capacity = DefinitionCapacity(block.BlockDefinition, null, grid.GridSize);
                    if (capacity == null)
                    {
                        tally.Unknown++;
                        continue;
                    }

                    double volume, mass;
                    long items;
                    Raw(inventory, out volume, out mass, out items);
                    var content = new RefreshPlanner.Content
                    {
                        Volume = (double)inventory.CurrentVolume,
                        Mass = (double)inventory.CurrentMass,
                        Entries = inventory.ItemCount,
                    };
                    RefreshPlanner.InventoryDecision decision = RefreshPlanner.DecideInventory(volume, mass, items, capacity, content, multiplier);
                    if (decision.Changes.Count == 0) continue;
                    if (decision.Changed) tally.Changes++;
                    if (decision.Overfill) tally.Overfills++;
                    if (apply)
                    {
                        if (decision.NewVolume.HasValue) MaxVolumeField.SetValue(inventory, (MyFixedPoint)decision.NewVolume.Value);
                        if (decision.NewMass.HasValue) MaxMassField.SetValue(inventory, decision.NewMass.Value >= RefreshPlanner.Unlimited ? MyFixedPoint.MaxValue : (MyFixedPoint)decision.NewMass.Value);
                        if (decision.NewItems.HasValue) MaxItemsField.SetValue(inventory, (int)Math.Min(int.MaxValue, decision.NewItems.Value));
                    }

                    if (tally.Details.Count < DetailCap)
                    {
                        var changes = new List<object>();
                        foreach (RefreshPlanner.FieldChange c in decision.Changes) changes.Add(RefreshPlanner.ChangeRow(c));
                        tally.Details.Add(new Dictionary<string, object>
                        {
                            { "block", BlockId(block.BlockDefinition.Id) }, { "at", new[] { block.Position.X, block.Position.Y, block.Position.Z } }, { "inventory", i },
                            { "outcome", decision.Outcome }, { "changes", changes }, { "items", inventory.ItemCount },
                        });
                    }
                }
            }

            Dictionary<string, object> row = tally.Row("sweep", apply);
            row["grid"] = BackupRunner.Id(grid.EntityId);
            row["gridName"] = grid.DisplayName;
            row["blocks"] = grid.BlocksCount;
            return row;
        }

        // ------------------------------------------------------------------
        // Catalog (swap validation, the desktop app's block list)
        // ------------------------------------------------------------------

        internal static Dictionary<string, RefreshPlanner.BlockInfo> Catalog(List<object> rows)
        {
            var catalog = new Dictionary<string, RefreshPlanner.BlockInfo>(StringComparer.Ordinal);
            if (MyDefinitionManager.Static == null) return catalog;
            foreach (MyDefinitionBase any in MyDefinitionManager.Static.GetAllDefinitions())
            {
                var definition = any as MyCubeBlockDefinition;
                if (definition == null) continue;
                var info = Info(definition);
                catalog[RefreshPlanner.NormalizeId(info.Id)] = info;
                if (rows == null) continue;
                RefreshPlanner.Capacity capacity = null;
                try
                {
                    capacity = DefinitionCapacity(definition, null, MyDefinitionManager.Static.GetCubeSize(definition.CubeSize));
                }
                catch (Exception)
                {
                }

                rows.Add(new Dictionary<string, object>
                {
                    { "id", info.Id }, { "name", info.DisplayName }, { "gridSize", info.CubeSize }, { "size", info.Size },
                    { "mounts", ShortKey(info.MountKey) }, { "public", info.Public },
                    { "inventoryM3", capacity == null ? null : RefreshPlanner.Num(capacity.Volume) },
                });
            }

            return catalog;
        }

        internal static RefreshPlanner.BlockInfo Info(MyCubeBlockDefinition definition)
        {
            var points = new List<double[]>();
            if (definition.MountPoints != null)
            {
                foreach (MyCubeBlockDefinition.MountPoint p in definition.MountPoints)
                {
                    points.Add(new double[]
                    {
                        p.Normal.X, p.Normal.Y, p.Normal.Z, p.Start.X, p.Start.Y, p.Start.Z, p.End.X, p.End.Y, p.End.Z,
                        p.ExclusionMask, p.PropertiesMask, p.Enabled ? 1 : 0,
                    });
                }
            }

            string name;
            try
            {
                name = definition.DisplayNameText;
            }
            catch (Exception)
            {
                name = null;
            }

            return new RefreshPlanner.BlockInfo
            {
                Id = BlockId(definition.Id), TypeId = RefreshPlanner.NormalizeId(definition.Id.TypeId.ToString()), CubeSize = definition.CubeSize.ToString(),
                Size = new[] { definition.Size.X, definition.Size.Y, definition.Size.Z }, MountKey = RefreshPlanner.MountKey(points), Public = definition.Public,
                DisplayName = name,
            };
        }

        private static string ShortKey(string key)
        {
            using (var sha = System.Security.Cryptography.SHA1.Create())
            {
                byte[] hash = sha.ComputeHash(Encoding.UTF8.GetBytes(key ?? string.Empty));
                var sb = new StringBuilder();
                for (int i = 0; i < 6; i++) sb.Append(hash[i].ToString("x2", CultureInfo.InvariantCulture));
                return sb.ToString();
            }
        }

        internal static string BlockId(MyDefinitionId id)
        {
            return RefreshPlanner.NormalizeId(id.TypeId.ToString()) + "/" + id.SubtypeName;
        }

        private static int[] Cell(MyObjectBuilder_CubeBlock block)
        {
            return new[] { block.Min.X, block.Min.Y, block.Min.Z };
        }

        // ------------------------------------------------------------------
        // Log and counters
        // ------------------------------------------------------------------

        private static void Record(string source, Dictionary<string, object> row)
        {
            int changes = (int)row["inventoriesFixed"], overfills = (int)row["overfills"], swaps = (int)row["swaps"], unknown = (int)row["definitionUnknown"];
            Count(source, Seen, 1);
            Count(source, Fixed, changes);
            Count(source, Overfills, overfills);
            Count(source, Swapped, swaps);
            Count(source, Unknown, unknown);
            if (changes == 0 && overfills == 0 && swaps == 0) return;
            Append(row);
            Log("refresh-fix", "source", source, "grid", Vault.Str(row, "grid") ?? "?", "mode", Vault.Str(row, "mode"),
                "fixed", changes.ToString(CultureInfo.InvariantCulture), "overfills", overfills.ToString(CultureInfo.InvariantCulture), "swaps", swaps.ToString(CultureInfo.InvariantCulture));
        }

        internal static void Append(Dictionary<string, object> row)
        {
            lock (Gate)
            {
                Recent.AddLast(row);
                while (Recent.Count > RecentCap) Recent.RemoveFirst();
                try
                {
                    if (LogPath != null) File.AppendAllText(LogPath, BackupPlugin.Json(row) + "\n");
                }
                catch (Exception error)
                {
                    _lastError = "log:" + error.Message;
                }
            }
        }

        private static void Count(string source, int slot, int n)
        {
            if (n == 0) return;
            lock (Gate)
            {
                long[] c;
                if (!Counters.TryGetValue(source, out c))
                {
                    c = new long[6];
                    Counters[source] = c;
                }

                c[slot] += n;
            }
        }

        internal static Dictionary<string, object> Status()
        {
            lock (Gate)
            {
                var counters = new Dictionary<string, object>();
                foreach (KeyValuePair<string, long[]> pair in Counters)
                {
                    counters[pair.Key] = new Dictionary<string, object>
                    {
                        { "grids", pair.Value[Seen] }, { "inventoriesFixed", pair.Value[Fixed] }, { "overfills", pair.Value[Overfills] },
                        { "swaps", pair.Value[Swapped] }, { "definitionUnknown", pair.Value[Unknown] }, { "skipped", pair.Value[Skipped] },
                    };
                }

                return new Dictionary<string, object>
                {
                    { "patch", _patch }, { "settings", _settings.ToDictionary() }, { "acceptedSwaps", _swaps.Count }, { "counters", counters },
                    { "errors", _errors }, { "lastError", _lastError }, { "sweepAvailable", CanSweep },
                };
            }
        }

        internal static List<object> RecentRows(int limit)
        {
            lock (Gate)
            {
                var rows = new List<object>();
                LinkedListNode<Dictionary<string, object>> node = Recent.Last;
                while (node != null && rows.Count < limit)
                {
                    rows.Add(node.Value);
                    node = node.Previous;
                }

                return rows;
            }
        }

        private static void Note(string what, Exception error)
        {
            lock (Gate)
            {
                _errors++;
                _lastError = what + ":" + BackupPlugin.Describe(error);
            }
        }

        private static void Log(string name, params string[] pairs)
        {
            Action<string, string[]> log = _log;
            if (log != null) log(name, pairs);
        }

        private static long NowMs()
        {
            return (long)(DateTime.UtcNow - new DateTime(1970, 1, 1, 0, 0, 0, DateTimeKind.Utc)).TotalMilliseconds;
        }
    }
}
