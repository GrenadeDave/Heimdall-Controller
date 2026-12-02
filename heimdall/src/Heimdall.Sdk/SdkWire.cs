using System;
using System.Collections.Generic;
using System.Globalization;

namespace Heimdall.Sdk.Wire
{
    /// <summary>
    /// The Heimdall SDK v1 wire: AppDomain data slots holding BCL types only, so
    /// neither side needs the other's assembly and load order does not matter
    /// (PLUGIN-ECOSYSTEM.md section 4, COMMANDS.md section 11).
    ///
    /// This file is compiled into Heimdall.Sdk.dll and, as a linked source,
    /// into the host (Heimdall.Native.Commands). Two copies of the SDK loaded
    /// from different folders still interoperate, because only the slot
    /// names and BCL values cross between them.
    /// </summary>
    internal static class SdkWire
    {
        /// <summary><c>List&lt;IDictionary&lt;string, object&gt;&gt;</c>: command definitions. Lock the list.</summary>
        public const string CommandsSlot = "heimdall.sdk.v1.commands";

        /// <summary><c>IDictionary&lt;string, object&gt;</c>: the newest cluster snapshot, replaced whole and never mutated.</summary>
        public const string ClusterSlot = "heimdall.sdk.v1.cluster";

        /// <summary><c>List&lt;Action&lt;IDictionary&lt;string, object&gt;&gt;&gt;</c>: event subscribers. Lock the list.</summary>
        public const string SubscribersSlot = "heimdall.sdk.v1.subscribers";

        /// <summary><c>Action&lt;IDictionary&lt;string, object&gt;&gt;</c>: publish an event (installed by the host; never blocks).</summary>
        public const string PublishSlot = "heimdall.sdk.v1.publish";

        /// <summary><c>string</c>: the host's version, present while a host is loaded.</summary>
        public const string HostSlot = "heimdall.sdk.v1.host";

        /// <summary>The existing Commands handler slot (COMMANDS.md section 10).</summary>
        public const string HandlerSlotPrefix = "heimdall.commands.handler.v1:";

        public const string CommandSchema = "heimdall.sdk.command.v1";
        public const string ClusterSchema = "heimdall.sdk.cluster.v1";
        public const string EventSchema = "heimdall.sdk.event.v1";
        public const string ExtensionPrefix = "ext.";
        public const int MaxWordChars = 24;
        public const int MaxUsageChars = 128;
        public const int MaxSummaryChars = 256;
        public const int MaxCooldownSeconds = 3600;
        public const int MaxCommandsPerHost = 64;

        /// <summary>Built-in chat words a plugin ID may not take (mirrors the Controller's reserved_plugin_id).</summary>
        private static readonly string[] Reserved =
        {
            "ext", "heimdall", "sdk", "all", "help", "motd", "players", "kick", "ban", "unban", "tp", "grids",
            "say", "save", "give", "promote", "demote", "vote", "backup", "kit", "kits"
        };

        /// <summary>Get or create a shared list slot. The AppDomain object is the one lock every copy can see.</summary>
        public static List<T> SharedList<T>(string slot)
        {
            var domain = AppDomain.CurrentDomain;
            lock (domain)
            {
                var list = domain.GetData(slot) as List<T>;
                if (list == null)
                {
                    list = new List<T>();
                    domain.SetData(slot, list);
                }

                return list;
            }
        }

        /// <summary><c>[a-z][a-z0-9-]{0,23}</c>.</summary>
        public static bool ValidWord(string value)
        {
            if (string.IsNullOrEmpty(value) || value.Length > MaxWordChars || value[0] < 'a' || value[0] > 'z')
            {
                return false;
            }

            foreach (var c in value)
            {
                if (!((c >= 'a' && c <= 'z') || (c >= '0' && c <= '9') || c == '-'))
                {
                    return false;
                }
            }

            return true;
        }

        public static bool ReservedPlugin(string plugin)
        {
            return Array.IndexOf(Reserved, plugin) >= 0;
        }

        public static string WireName(string plugin, string name)
        {
            return ExtensionPrefix + plugin + "." + name;
        }

        public static string Text(IDictionary<string, object> data, string key)
        {
            object value;
            return data != null && data.TryGetValue(key, out value) && value != null
                ? Convert.ToString(value, CultureInfo.InvariantCulture)
                : string.Empty;
        }

        public static long Number(IDictionary<string, object> data, string key)
        {
            object value;
            if (data == null || !data.TryGetValue(key, out value) || value == null)
            {
                return 0;
            }

            try
            {
                return Convert.ToInt64(value, CultureInfo.InvariantCulture);
            }
            catch (Exception)
            {
                return 0;
            }
        }

        public static long NowUnixMs()
        {
            return (DateTime.UtcNow.Ticks - 621355968000000000L) / TimeSpan.TicksPerMillisecond;
        }
    }
}
