using System;
using System.Collections.Generic;
using System.Globalization;

namespace Heimdall.Native.Backup
{
    /// <summary>
    /// Publishes Backup's SDK events through the host's <c>heimdall.sdk.v1.publish</c> slot
    /// (PLUGIN-ECOSYSTEM.md 4.3), without any reference to Heimdall.Sdk or Commands:
    ///   backup.archived  archiveId, reason, entityIds   (every verified capture)
    ///   cleanup.run      jobId, removed, archived       (every finished cleanup job)
    /// The slot is installed by Commands; when it is absent the event is skipped.
    /// </summary>
    internal static class SdkEvents
    {
        public const string PublishSlot = "heimdall.sdk.v1.publish";
        public const string Schema = "heimdall.sdk.event.v1";
        public const string Source = "heimdall.native.backup";

        /// <summary>Returns "published", "no-host" or "failed:&lt;Type&gt;" (never throws, never blocks).</summary>
        public static string Publish(string kind, params object[] pairs)
        {
            var publish = AppDomain.CurrentDomain.GetData(PublishSlot) as Action<IDictionary<string, object>>;
            if (publish == null) return "no-host";
            var data = new Dictionary<string, object>
            {
                { "schema", Schema },
                { "kind", kind },
                { "source", Source },
                { "atUnixMs", DateTimeOffset.UtcNow.ToUnixTimeMilliseconds() },
            };
            for (int i = 0; i + 1 < pairs.Length; i += 2) data[Convert.ToString(pairs[i], CultureInfo.InvariantCulture)] = pairs[i + 1];
            try
            {
                publish(data);
                return "published";
            }
            catch (Exception e)
            {
                return "failed:" + e.GetType().Name;
            }
        }
    }
}
