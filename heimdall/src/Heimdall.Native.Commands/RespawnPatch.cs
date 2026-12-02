using System;
using System.Reflection;
using HarmonyLib;
using Sandbox.Game.Entities.Cube;
using Sandbox.Game.World;
using SpaceEngineers.Game.World;
using VRage.Game.Components;
using VRage.Network;

namespace Heimdall.Native.Commands
{
    /// <summary>
    /// L5 slice H: three patches, installed with the player-chat patch (same engine
    /// fingerprint gate).
    /// <list type="bullet">
    /// <item><c>MyTerminalBlock.OnCustomDataChanged</c> is the server-side network
    /// handler for a client's Custom Data edit. The prefix reads who sent it
    /// (<c>MyEventContext.Current.Sender</c>); the postfix hands the edit to the
    /// plugin. Edits made on the server itself (mods, scripts) don't come through here;
    /// the grant's Custom Data hash catches them.</item>
    /// <item><c>MyRespawnComponent.CanPlayerSpawn</c> postfix: where Keen says no, a
    /// valid shared grant can say yes. It never turns a yes into a no.</item>
    /// <item><c>MySpaceRespawnComponent.SpawnInRespawn</c> prefix: records a shared
    /// respawn (cooldown and audit).</item>
    /// </list>
    /// </summary>
    internal static class RespawnPatch
    {
        [ThreadStatic] private static ulong _editor;
        [ThreadStatic] private static bool _editorKnown;

        /// <summary>Set while the plugin asks Keen's own rule, so the postfix stays out.</summary>
        [ThreadStatic] internal static bool Bypass;

        public static string Install(object harmonyObject)
        {
            var harmony = harmonyObject as HarmonyLib.Harmony;
            if (harmony == null)
            {
                return "refused:no-heimdall";
            }

            const BindingFlags Any = BindingFlags.Instance | BindingFlags.Static | BindingFlags.Public | BindingFlags.NonPublic;
            var edit = typeof(MyTerminalBlock).GetMethod("OnCustomDataChanged", Any, null, new[] { typeof(string) }, null);
            var canSpawn = typeof(MyRespawnComponent).GetMethod("CanPlayerSpawn", Any, null, new[] { typeof(long), typeof(bool) }, null);
            var spawnIn = typeof(MySpaceRespawnComponent).GetMethod("SpawnInRespawn", Any);
            if (edit == null || canSpawn == null || spawnIn == null)
            {
                return "refused:target-missing:" + (edit == null ? "edit " : string.Empty) + (canSpawn == null ? "canSpawn " : string.Empty) +
                       (spawnIn == null ? "spawnIn" : string.Empty);
            }

            harmony.Patch(edit, prefix: Method("EditPrefix"), postfix: Method("EditPostfix"));
            harmony.Patch(canSpawn, postfix: Method("CanSpawnPostfix"));
            harmony.Patch(spawnIn, prefix: Method("SpawnInPrefix"));
            return "installed";
        }

        private static HarmonyMethod Method(string name)
        {
            return new HarmonyMethod(typeof(RespawnPatch).GetMethod(name, BindingFlags.Static | BindingFlags.Public));
        }

        public static void EditPrefix()
        {
            try
            {
                var context = MyEventContext.Current;
                _editorKnown = !context.IsLocallyInvoked;
                _editor = _editorKnown ? context.Sender.Value : 0UL;
            }
            catch (Exception)
            {
                _editorKnown = false;
                _editor = 0;
            }
        }

        public static void EditPostfix(MyTerminalBlock __instance)
        {
            var plugin = CommandsPlugin.Instance;
            var editor = _editorKnown ? _editor : 0UL;
            _editorKnown = false;
            _editor = 0;
            if (plugin == null || __instance == null)
            {
                return;
            }

            try
            {
                plugin.OnSpawnBlockEditedBySteam(__instance, editor);
            }
            catch (Exception)
            {
            }
        }

        public static void CanSpawnPostfix(MyRespawnComponent __instance, long playerId, ref bool __result)
        {
            if (__result || Bypass)
            {
                return;
            }

            var plugin = CommandsPlugin.Instance;
            if (plugin == null)
            {
                return;
            }

            try
            {
                __result = plugin.SharedSpawnAllowed(__instance, playerId);
            }
            catch (Exception)
            {
                // Never widen access on an error.
            }
        }

        public static void SpawnInPrefix(MyPlayer player, MyRespawnComponent respawn)
        {
            var plugin = CommandsPlugin.Instance;
            if (plugin == null || player == null || respawn == null)
            {
                return;
            }

            try
            {
                plugin.OnRespawnAt(respawn, player.Identity != null ? player.Identity.IdentityId : 0L);
            }
            catch (Exception)
            {
            }
        }
    }
}
