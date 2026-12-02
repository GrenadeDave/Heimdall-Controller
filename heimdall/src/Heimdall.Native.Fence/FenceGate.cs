using System;
using System.Collections.Generic;
using System.Globalization;
using System.Reflection;
using System.Threading;
using HarmonyLib;
using Sandbox.Game;
using Sandbox.Game.Entities;
using Sandbox.Game.Entities.Cube;
using VRage;

namespace Heimdall.Native.Fence
{
    /// <summary>
    /// The source write fence (slice D). Every pinned write path on a fenced
    /// grid is refused, from any thread: block add/remove, damage, grinding
    /// and welding, paint and skin, ownership, grid rename, terminal name and
    /// custom data, and inventory adds, removes and transfers.
    ///
    /// Each path is pinned by its exact signature on the proven build. Install
    /// is all or nothing: if any pin is missing, nothing is patched and the
    /// channel mode refuses to run (a partial fence is worse than none).
    /// Where a path returns an amount, the refusal reports zero moved, never
    /// "all moved", so a caller cannot lose items.
    /// </summary>
    internal static class FenceGate
    {
        internal sealed class Pin
        {
            public Type Type;
            public string Signature;
            public string Category;

            public Pin(Type type, string category, string signature)
            {
                Type = type;
                Category = category;
                Signature = signature;
            }
        }

        private static readonly object Gate = new object();
        private static HashSet<long> _fenced = new HashSet<long>();
        private static readonly Dictionary<MethodBase, string> Categories = new Dictionary<MethodBase, string>();
        private static readonly Dictionary<string, long> Blocked = new Dictionary<string, long>(StringComparer.Ordinal);
        private static long _blockedTotal;

        public static List<Pin> Pins()
        {
            var slim = typeof(MySlimBlock);
            var grid = typeof(MyCubeGrid);
            var terminal = typeof(MyTerminalBlock);
            var inventory = typeof(MyInventory);
            // Client terminal property changes (on/off, sliders, toggles, any
            // Sync<T> of a block or grid) all arrive through this one server
            // RPC; refusing it drops the change server side.
            var propertySync = typeof(MyCubeGrid).Assembly.GetType("Sandbox.Game.Replication.StateGroups.MyPropertySyncStateGroup") ?? typeof(MissingType);
            return new List<Pin>
            {
                new Pin(propertySync, "terminal-property", "Void SyncPropertyChanged_Implementation(Byte, Double, VRage.Library.Collections.BitReaderWriter)"),
                new Pin(grid, "blocks", "Void RemoveBlock(Sandbox.Game.Entities.Cube.MySlimBlock, Boolean)"),
                new Pin(grid, "blocks", "Sandbox.Game.Entities.Cube.MySlimBlock AddBlock(VRage.Game.MyObjectBuilder_CubeBlock, Boolean)"),
                new Pin(slim, "damage", "Boolean DoDamage(Single, VRage.Utils.MyStringHash, Boolean, System.Nullable`1[VRage.Game.ModAPI.MyHitInfo], Int64, Int64, Boolean, System.Nullable`1[VRage.Utils.MyStringHash])"),
                new Pin(slim, "damage", "Void DoDamage(Single, VRage.Utils.MyStringHash, System.Nullable`1[VRage.Game.ModAPI.MyHitInfo], Boolean, Int64, System.Nullable`1[VRage.Utils.MyStringHash])"),
                new Pin(slim, "damage", "Void DoDamageInternal(Single, VRage.Utils.MyStringHash, Boolean, System.Nullable`1[VRage.Game.ModAPI.MyHitInfo], Int64, System.Nullable`1[VRage.Utils.MyStringHash])"),
                new Pin(slim, "grind", "Void DecreaseMountLevel(Single, VRage.Game.Entity.MyInventoryBase, Boolean, Int64, Boolean)"),
                new Pin(slim, "weld", "Boolean IncreaseMountLevel(Single, Int64, VRage.Game.Entity.MyInventoryBase, Single, Boolean, VRage.Game.MyOwnershipShareModeEnum, Boolean, Boolean)"),
                new Pin(grid, "paint", "Boolean ChangeColorAndSkin(Sandbox.Game.Entities.Cube.MySlimBlock, System.Nullable`1[VRageMath.Vector3], System.Nullable`1[VRage.Utils.MyStringHash])"),
                new Pin(grid, "paint", "Void ColorBlocks(VRageMath.Vector3I, VRageMath.Vector3I, VRageMath.Vector3, Boolean)"),
                new Pin(grid, "paint", "Void SkinBlocks(VRageMath.Vector3I, VRageMath.Vector3I, System.Nullable`1[VRageMath.Vector3], System.Nullable`1[VRage.Utils.MyStringHash], Boolean)"),
                new Pin(grid, "paint", "Void ColorGrid(VRageMath.Vector3, Boolean)"),
                new Pin(grid, "paint", "Void SkinGrid(VRageMath.Vector3, VRage.Utils.MyStringHash, Boolean, Boolean, Boolean)"),
                new Pin(grid, "ownership", "Void ChangeOwner(Sandbox.Game.Entities.MyCubeBlock, Int64, Int64)"),
                new Pin(grid, "rename", "Void OnChangeDisplayNameRequest(System.String)"),
                new Pin(terminal, "terminal", "Void SetCustomName(System.String)"),
                new Pin(terminal, "terminal", "Void SetCustomName(System.Text.StringBuilder)"),
                new Pin(terminal, "terminal", "Void SetCustomData_Internal(System.String, Boolean)"),
                new Pin(inventory, "inventory", "Boolean AddItems(VRage.MyFixedPoint, VRage.ObjectBuilders.MyObjectBuilder_Base, System.Nullable`1[System.UInt32], Int32)"),
                new Pin(inventory, "inventory", "Void RemoveItems(UInt32, System.Nullable`1[VRage.MyFixedPoint], Boolean, Boolean, System.Nullable`1[VRageMath.MatrixD], System.Action`2[VRage.Game.MyDefinitionId,VRage.Game.Entity.MyEntity], Boolean)"),
                new Pin(inventory, "inventory", "VRage.MyFixedPoint Transfer(Sandbox.Game.MyInventory, Sandbox.Game.MyInventory, UInt32, Int32, System.Nullable`1[VRage.MyFixedPoint], Boolean)"),
                new Pin(inventory, "inventory", "VRage.MyFixedPoint Transfer(Sandbox.Game.MyInventory, Sandbox.Game.MyInventory, VRage.Game.MyDefinitionId, VRage.Game.MyItemFlags, System.Nullable`1[VRage.MyFixedPoint], Boolean)"),
                new Pin(inventory, "inventory", "Void TransferByUser(Sandbox.Game.MyInventory, Sandbox.Game.MyInventory, UInt32, Int32, System.Nullable`1[VRage.MyFixedPoint])"),
                new Pin(inventory, "inventory", "Void Clear(Boolean)"),
                new Pin(inventory, "inventory", "VRage.MyFixedPoint RemoveItemsOfType(VRage.MyFixedPoint, VRage.Game.MyDefinitionId, VRage.Game.MyItemFlags, Boolean)"),
                new Pin(inventory, "inventory", "Boolean RemoveItemsOfType(VRage.MyFixedPoint, VRage.Game.MyObjectBuilder_PhysicalObject, Boolean, Boolean)"),
            };
        }

        /// <summary>
        /// Resolve every pin, then patch. Returns the list of pins that could not
        /// be resolved; when it is not empty nothing was patched.
        /// </summary>
        public static List<string> Install(HarmonyLib.Harmony harmony, List<string> installed)
        {
            var resolved = new List<KeyValuePair<Pin, MethodInfo>>();
            var missing = new List<string>();
            foreach (var pin in Pins())
            {
                MethodInfo found = null;
                foreach (var method in pin.Type.GetMethods(BindingFlags.Public | BindingFlags.NonPublic | BindingFlags.Instance | BindingFlags.Static | BindingFlags.DeclaredOnly))
                {
                    if (method.ToString() == pin.Signature)
                    {
                        found = method;
                        break;
                    }
                }

                HarmonyMethod prefix = found == null ? null : PrefixFor(found);
                if (found == null || prefix == null)
                {
                    missing.Add(pin.Type.Name + "." + pin.Signature);
                    continue;
                }

                resolved.Add(new KeyValuePair<Pin, MethodInfo>(pin, found));
            }

            if (missing.Count > 0)
            {
                return missing;
            }

            try
            {
                foreach (var pair in resolved)
                {
                    lock (Gate)
                    {
                        Categories[pair.Value] = pair.Key.Category;
                    }

                    harmony.Patch(pair.Value, prefix: PrefixFor(pair.Value));
                    installed.Add(pair.Key.Category + ":" + pair.Key.Type.Name + "." + pair.Value.Name);
                }
            }
            catch (Exception error)
            {
                // Never leave a partial fence behind.
                try { harmony.UnpatchAll(harmony.Id); } catch (Exception) { }
                installed.Clear();
                missing.Add("patch-failed: " + error.GetType().Name + ": " + error.Message);
            }

            return missing;
        }

        private static HarmonyMethod PrefixFor(MethodInfo method)
        {
            string name;
            if (method.IsStatic)
            {
                var parameters = method.GetParameters();
                if (parameters.Length < 2 || parameters[0].ParameterType != typeof(MyInventory) || parameters[1].ParameterType != typeof(MyInventory))
                {
                    return null;
                }

                name = method.ReturnType == typeof(MyFixedPoint) ? "StaticTransferAmount"
                     : method.ReturnType == typeof(void) ? "StaticTransfer" : null;
            }
            else
            {
                name = method.ReturnType == typeof(void) ? "InstanceVoid"
                     : method.ReturnType == typeof(bool) ? "InstanceBool"
                     : method.ReturnType == typeof(MyFixedPoint) ? "InstanceAmount"
                     : method.ReturnType == typeof(MySlimBlock) ? "InstanceSlim" : null;
            }

            return name == null ? null : new HarmonyMethod(typeof(FenceGate).GetMethod(name, BindingFlags.Static | BindingFlags.NonPublic));
        }

        // ------------------------------------------------------------------
        // The fence set (copy-on-write; readers never lock).
        // ------------------------------------------------------------------

        public static void Engage(long entityId)
        {
            lock (Gate)
            {
                if (_fenced.Contains(entityId))
                {
                    return;
                }

                var next = new HashSet<long>(_fenced) { entityId };
                Volatile.Write(ref _fenced, next);
            }
        }

        /// <summary>Copy-on-write removal: only an operator-abandoned attempt releases a fence.</summary>
        public static void Release(long entityId)
        {
            lock (Gate)
            {
                if (!_fenced.Contains(entityId))
                {
                    return;
                }

                var next = new HashSet<long>(_fenced);
                next.Remove(entityId);
                Volatile.Write(ref _fenced, next);
            }
        }

        public static bool IsFenced(long entityId)
        {
            return Volatile.Read(ref _fenced).Contains(entityId);
        }

        /// <summary>The current fence set. Copy-on-write: the returned set is never changed; don't change it.</summary>
        public static ICollection<long> Fenced()
        {
            return Volatile.Read(ref _fenced);
        }

        public static long BlockedTotal
        {
            get { return Interlocked.Read(ref _blockedTotal); }
        }

        public static string BlockedByCategory()
        {
            lock (Gate)
            {
                var parts = new List<string>();
                foreach (var pair in Blocked)
                {
                    parts.Add(pair.Key + "=" + pair.Value.ToString(CultureInfo.InvariantCulture));
                }

                parts.Sort(StringComparer.Ordinal);
                return string.Join(",", parts.ToArray());
            }
        }

        public static long BlockedIn(string category)
        {
            lock (Gate)
            {
                long count;
                return Blocked.TryGetValue(category, out count) ? count : 0;
            }
        }

        /// <summary>Stands in for a type that did not resolve, so the pin is reported missing.</summary>
        private sealed class MissingType
        {
        }

        private static readonly Dictionary<Type, PropertyInfo> OwnerProperty = new Dictionary<Type, PropertyInfo>();
        private static readonly Dictionary<Type, PropertyInfo> InstanceProperty = new Dictionary<Type, PropertyInfo>();

        private static PropertyInfo Cached(Dictionary<Type, PropertyInfo> cache, Type type, string name)
        {
            lock (cache)
            {
                PropertyInfo property;
                if (!cache.TryGetValue(type, out property))
                {
                    property = type.GetProperty(name, BindingFlags.Public | BindingFlags.NonPublic | BindingFlags.Instance);
                    cache[type] = property;
                }

                return property;
            }
        }

        /// <summary>The entity a property-sync group belongs to: Owner (a replicable) → Instance.</summary>
        private static object SyncedEntity(object group)
        {
            var owner = Cached(OwnerProperty, group.GetType(), "Owner");
            var replicable = owner == null ? null : owner.GetValue(group, null);
            if (replicable == null)
            {
                return null;
            }

            var instance = Cached(InstanceProperty, replicable.GetType(), "Instance");
            return instance == null ? null : instance.GetValue(replicable, null);
        }

        private static long GridOf(object subject)
        {
            if (subject != null && subject.GetType().Name == "MyPropertySyncStateGroup")
            {
                subject = SyncedEntity(subject);
            }

            var grid = subject as MyCubeGrid;
            if (grid != null) return grid.EntityId;
            var slim = subject as MySlimBlock;
            if (slim != null) return slim.CubeGrid == null ? 0 : slim.CubeGrid.EntityId;
            var block = subject as MyCubeBlock;
            if (block != null) return block.CubeGrid == null ? 0 : block.CubeGrid.EntityId;
            var inventory = subject as MyInventory;
            if (inventory != null)
            {
                var owner = inventory.Entity as MyCubeBlock;
                return owner == null || owner.CubeGrid == null ? 0 : owner.CubeGrid.EntityId;
            }

            return 0;
        }

        private static bool Refused(object subject, MethodBase original)
        {
            var fenced = Volatile.Read(ref _fenced);
            if (fenced.Count == 0)
            {
                return false;
            }

            var grid = GridOf(subject);
            if (grid == 0 || !fenced.Contains(grid))
            {
                return false;
            }

            Interlocked.Increment(ref _blockedTotal);
            lock (Gate)
            {
                string category;
                if (original == null || !Categories.TryGetValue(original, out category))
                {
                    category = "unknown";
                }

                long count;
                Blocked.TryGetValue(category, out count);
                Blocked[category] = count + 1;
            }

            return true;
        }

        // Heimdall prefixes: return false to skip the original.
        private static bool InstanceVoid(object __instance, MethodBase __originalMethod)
        {
            return !Refused(__instance, __originalMethod);
        }

        private static bool InstanceBool(object __instance, MethodBase __originalMethod, ref bool __result)
        {
            if (!Refused(__instance, __originalMethod)) return true;
            __result = false;
            return false;
        }

        private static bool InstanceAmount(object __instance, MethodBase __originalMethod, ref MyFixedPoint __result)
        {
            if (!Refused(__instance, __originalMethod)) return true;
            __result = 0;
            return false;
        }

        private static bool InstanceSlim(object __instance, MethodBase __originalMethod, ref MySlimBlock __result)
        {
            if (!Refused(__instance, __originalMethod)) return true;
            __result = null;
            return false;
        }

        private static bool StaticTransfer(MyInventory __0, MyInventory __1, MethodBase __originalMethod)
        {
            return !(Refused(__0, __originalMethod) || Refused(__1, __originalMethod));
        }

        private static bool StaticTransferAmount(MyInventory __0, MyInventory __1, MethodBase __originalMethod, ref MyFixedPoint __result)
        {
            if (!(Refused(__0, __originalMethod) || Refused(__1, __originalMethod))) return true;
            __result = 0;
            return false;
        }
    }
}
