using System;
using System.Reflection;
using System.Runtime.CompilerServices;
using Sandbox.Game.Entities;
using VRage.Game;
using VRage.ObjectBuilders;

namespace Heimdall.Native.Backup
{
    /// <summary>
    /// L2-12: the two prefixes behind BlockRefresh. HarmonyLib types appear only in this
    /// class, called from a non-inlined method inside a try, so a missing 0Harmony.dll
    /// turns into "refused:..." instead of a plugin that fails to load.
    ///
    ///   MyCubeGrid.Init(MyObjectBuilder_EntityBase)  every grid entry, before any block exists
    ///   MyCubeGrid.BuildBlockRequestInternal(..., MyObjectBuilder_CubeBlock blockObjectBuilder, ..., bool isProjection)
    ///                                                one block built from a projection
    /// </summary>
    internal static class RefreshPatchInstaller
    {
        internal const string HarmonyId = "heimdall.native.backup.refresh";

        [MethodImpl(MethodImplOptions.NoInlining)]
        internal static string Install()
        {
            return RefreshPatch.Install();
        }
    }

    internal static class RefreshPatch
    {
        private const BindingFlags Any = BindingFlags.Instance | BindingFlags.Static | BindingFlags.Public | BindingFlags.NonPublic;

        internal static string Install()
        {
            MethodInfo init = typeof(MyCubeGrid).GetMethod("Init", Any, null, new[] { typeof(MyObjectBuilder_EntityBase) }, null);
            MethodInfo build = typeof(MyCubeGrid).GetMethod("BuildBlockRequestInternal", Any);
            if (init == null) return "refused:target-missing:MyCubeGrid.Init";
            var harmony = new HarmonyLib.Harmony(RefreshPatchInstaller.HarmonyId);
            harmony.Patch(init, prefix: new HarmonyLib.HarmonyMethod(typeof(RefreshPatch).GetMethod("InitPrefix", BindingFlags.Static | BindingFlags.Public)));
            string state = "installed:init";
            if (build != null && HasParameters(build))
            {
                harmony.Patch(build, prefix: new HarmonyLib.HarmonyMethod(typeof(RefreshPatch).GetMethod("BuildPrefix", BindingFlags.Static | BindingFlags.Public)));
                state += "+projector";
            }

            return state;
        }

        private static bool HasParameters(MethodInfo method)
        {
            bool builder = false, projection = false;
            foreach (ParameterInfo p in method.GetParameters())
            {
                if (p.Name == "blockObjectBuilder" && p.ParameterType == typeof(MyObjectBuilder_CubeBlock)) builder = true;
                if (p.Name == "isProjection" && p.ParameterType == typeof(bool)) projection = true;
            }

            return builder && projection;
        }

        public static void InitPrefix(MyObjectBuilder_EntityBase objectBuilder)
        {
            BlockRefresh.OnGridInit(objectBuilder);
        }

        public static void BuildPrefix(MyCubeGrid __instance, MyObjectBuilder_CubeBlock blockObjectBuilder, bool isProjection)
        {
            if (!isProjection) return;
            BlockRefresh.OnBuildBlock(blockObjectBuilder, true, __instance);
        }
    }
}
