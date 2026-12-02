using System;
using System.Reflection;
using HarmonyLib;
using Sandbox.Engine.Multiplayer;
using VRage.Network;

namespace Heimdall.Native.Commands
{
    /// <summary>
    /// Player chat on a dedicated server arrives in
    /// <c>MyMultiplayerBase.OnChatMessageReceived_Server(ChatMsg)</c> and is
    /// broadcast from there; it never reaches <c>MyChatCommandSystem</c>. This
    /// prefix takes '!' messages and skips the broadcast, so commands stay out
    /// of global chat. Installed only on the pinned engine build.
    /// </summary>
    internal static class PlayerChatPatch
    {
        public static string Install(string id, out object instance)
        {
            instance = null;
            var target = typeof(MyMultiplayerBase).GetMethod(
                "OnChatMessageReceived_Server",
                BindingFlags.Static | BindingFlags.Instance | BindingFlags.Public | BindingFlags.NonPublic);
            if (target == null)
            {
                return "refused:target-missing";
            }

            var harmony = new HarmonyLib.Harmony(id);
            harmony.Patch(target, prefix: new HarmonyMethod(typeof(PlayerChatPatch).GetMethod("Prefix", BindingFlags.Static | BindingFlags.Public)));
            instance = harmony;
            return "installed";
        }

        /// <summary>False skips the original: the message is not broadcast.</summary>
        public static bool Prefix(ChatMsg msg)
        {
            var plugin = CommandsPlugin.Instance;
            if (plugin == null)
            {
                return true;
            }

            try
            {
                // L9-01: the author is the client's claim; the sender is the network's.
                var context = MyEventContext.Current;
                var sender = context.Sender.Value;
                if (!ChatAuthor.Accepts(context.IsValid, context.IsLocallyInvoked, sender, msg.Author))
                {
                    plugin.ReportForgedAuthor(sender, msg.Author);
                    return false;
                }

                return plugin.OnPlayerChat(msg.Author, msg.Text, msg.Channel);
            }
            catch (Exception)
            {
                return true;
            }
        }
    }
}
