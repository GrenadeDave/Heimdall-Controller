using System;
using System.Collections.Generic;
using System.Reflection;
using HarmonyLib;
using Sandbox.Game.Entities;
using Sandbox.Game.Entities.Blocks;
using Sandbox.Game.Entities.Interfaces;
using Sandbox.Game.Weapons;
using VRage.Game.Entity;

namespace Heimdall.Native.Commands
{
    /// <summary>
    /// L5-10: a postfix on <c>MyLargeTurretTargetingSystem.IsValidTarget(MyEntity)</c>, Keen's
    /// per-candidate test for large turrets (gatling, missile, interior). Where Keen says
    /// yes, PvE can say no: a player's turret never picks another player's character or
    /// grid inside PvE. It never turns a no into a yes. Installed with the player-chat
    /// patch (same engine fingerprint gate). The damage rule holds without it.
    /// </summary>
    internal static class PvePatch
    {
        private static FieldInfo _receiver;

        public static string Install(object harmonyObject)
        {
            var harmony = harmonyObject as HarmonyLib.Harmony;
            if (harmony == null)
            {
                return "refused:no-heimdall";
            }

            const BindingFlags Any = BindingFlags.Instance | BindingFlags.Public | BindingFlags.NonPublic;
            var target = typeof(MyLargeTurretTargetingSystem).GetMethod("IsValidTarget", Any, null, new[] { typeof(MyEntity) }, null);
            _receiver = typeof(MyLargeTurretTargetingSystem).GetField("m_targetReceiver", Any);
            if (target == null || _receiver == null)
            {
                return "refused:target-missing";
            }

            harmony.Patch(target, postfix: new HarmonyMethod(typeof(PvePatch).GetMethod("IsValidTargetPostfix", BindingFlags.Static | BindingFlags.Public)));
            return "installed";
        }

        /// <summary>
        /// L5-15b (L9-03 #2), L5-15c: prefixes on Keen's server-side build requests and merges: placing blocks
        /// (<c>MyCubeGrid.BuildBlocksRequest</c>), area and symmetry placement
        /// (<c>BuildBlocksAreaRequest</c>) and welding a projection
        /// (<c>MyProjectorBase.BuildInternal</c>). Inside PvE a request onto another
        /// player's grid is dropped (<see cref="CommandsPlugin.PveBuildAllows"/>). Returns
        /// "installed:N" with the number of methods patched.
        /// </summary>
        public static string InstallBuild(object harmonyObject)
        {
            var harmony = harmonyObject as HarmonyLib.Harmony;
            if (harmony == null)
            {
                return "refused:no-heimdall";
            }

            const BindingFlags Any = BindingFlags.Instance | BindingFlags.Public | BindingFlags.NonPublic;
            var patched = 0;
            var missing = string.Empty;
            // L5-16: paste-to-grid (a client's clipboard paste onto an existing grid) too.
            var prefixes = new Dictionary<string, string>
            {
                { "BuildBlocksRequest", "GridBuildPrefix" },
                { "BuildBlocksAreaRequest", "GridAreaPrefix" },
                { "PasteBlocksToGridServer_Implementation", "GridPastePrefix" }
            };
            foreach (var pair in prefixes)
            {
                var method = typeof(MyCubeGrid).GetMethod(pair.Key, Any);
                if (method == null)
                {
                    missing += pair.Key + ",";
                    continue;
                }

                harmony.Patch(method, prefix: new HarmonyMethod(typeof(PvePatch).GetMethod(pair.Value, BindingFlags.Static | BindingFlags.Public)));
                patched++;
            }

            var projector = typeof(MyProjectorBase).GetMethod("BuildInternal", Any);
            if (projector == null)
            {
                missing += "BuildInternal,";
            }
            else
            {
                harmony.Patch(projector, prefix: new HarmonyMethod(typeof(PvePatch).GetMethod("ProjectorBuildPrefix", BindingFlags.Static | BindingFlags.Public)));
                patched++;
            }

            // L5-15c (L9-03 follow-up): merges have no network sender; both Keen callers
            // (MyCubeGrid.DetectMerge, MyShipMergeBlock.UpdateBeforeSimulation10) take a
            // null result as "not merged".
            foreach (var name in new[] { "MergeGrid_Static", "MergeGrid_MergeBlock" })
            {
                var method = typeof(MyCubeGrid).GetMethod(name, Any);
                if (method == null)
                {
                    missing += name + ",";
                    continue;
                }

                harmony.Patch(method, prefix: new HarmonyMethod(typeof(PvePatch).GetMethod(name == "MergeGrid_Static" ? "StaticMergePrefix" : "MergeBlockPrefix", BindingFlags.Static | BindingFlags.Public)));
                patched++;
            }

            return patched == 6 ? "installed:6" : "partial:" + patched + (missing.Length > 0 ? ":missing=" + missing.TrimEnd(',') : string.Empty);
        }

        /// <summary>False with a null result: Keen leaves the two grids apart.</summary>
        public static bool StaticMergePrefix(MyCubeGrid __instance, MyCubeGrid __0, ref MyCubeGrid __result)
        {
            if (CommandsPlugin.PveMergeAllows(__instance, __0, "static"))
            {
                return true;
            }

            __result = null;
            return false;
        }

        public static bool MergeBlockPrefix(MyCubeGrid __instance, MyCubeGrid __0, ref MyCubeGrid __result)
        {
            if (CommandsPlugin.PveMergeAllows(__instance, __0, "merge-block"))
            {
                return true;
            }

            __result = null;
            return false;
        }

        /// <summary>False drops the request (nothing is built, nothing is used up).</summary>
        public static bool GridBuildPrefix(MyCubeGrid __instance)
        {
            return CommandsPlugin.PveBuildAllows(__instance, "place");
        }

        public static bool GridAreaPrefix(MyCubeGrid __instance)
        {
            return CommandsPlugin.PveBuildAllows(__instance, "area");
        }

        public static bool GridPastePrefix(MyCubeGrid __instance)
        {
            return CommandsPlugin.PveBuildAllows(__instance, "paste");
        }

        /// <summary>
        /// BuildInternal(cubeBlockPosition, owner, builder, requestInstant, builtBy). A ship welder
        /// calls it on the server with no network sender, passing its own BuiltBy as
        /// <c>builtBy</c> (L5-16): that identity decides when there is no sender.
        /// </summary>
        public static bool ProjectorBuildPrefix(MyProjectorBase __instance, long __1, long __4)
        {
            return __instance == null || CommandsPlugin.PveBuildAllows(__instance.CubeGrid, "projection", __4 != 0 ? __4 : __1);
        }

        public static void IsValidTargetPostfix(object __instance, MyEntity target, ref bool __result)
        {
            if (!__result)
            {
                return;
            }

            try
            {
                var receiver = _receiver.GetValue(__instance) as IMyTargetingReceiver;
                if (receiver != null && !CommandsPlugin.PveTurretAllows(receiver.OwnerIdentityId, target))
                {
                    __result = false;
                }
            }
            catch (Exception)
            {
                // Leave Keen's answer.
            }
        }
    }
}
