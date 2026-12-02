using System;
using System.Collections.Generic;
using System.IO;
using System.Web.Script.Serialization;

namespace Heimdall.Native.Destination
{
    /// <summary>
    /// Publishes the SDK <c>transfer</c> event (heimdall/COMMANDS.md section 13)
    /// through the <c>heimdall.sdk.v1.publish</c> AppDomain slot, with no
    /// reference to the SDK or to Commands. Shared verbatim by Destination and
    /// Fence.
    ///
    /// Once per transfer per node: a marker file in the transfer's own
    /// directory is created exclusively before the publish. A restart, a
    /// replayed answer or a second terminal path finds the marker and publishes
    /// nothing, so a subscriber never sees a transfer twice from one node (at
    /// most once: a crash between the marker and the publish loses the event).
    /// </summary>
    public static class SdkEvents
    {
        public const string Slot = "heimdall.sdk.v1.publish";
        public const string Schema = "heimdall.sdk.event.v1";
        public const string KindTransfer = "transfer";
        public const string MarkerFile = "sdk-transfer-event.json";
        public const string Outbound = "outbound";
        public const string Inbound = "inbound";
        public const string Committed = "committed";
        public const string Aborted = "aborted";
        public const string Refused = "refused";
        public const int MaxDetail = 200;

        /// <summary>Test seam: replaces the AppDomain slot when set.</summary>
        public static Action<IDictionary<string, object>> PublishOverride;

        /// <summary>
        /// The event fields exactly as subscribers see them. Pure: no slot, no
        /// files. Null names, players and detail become empty values.
        /// </summary>
        public static Dictionary<string, object> Transfer(
            string source,
            string transferId,
            string direction,
            string peerNode,
            string outcome,
            long[] entityIds,
            string[] gridNames,
            string[] playerSteamIds,
            string detail,
            long atUnixMs)
        {
            detail = detail ?? string.Empty;
            if (detail.Length > MaxDetail)
            {
                detail = detail.Substring(0, MaxDetail);
            }

            return new Dictionary<string, object>
            {
                { "schema", Schema },
                { "kind", KindTransfer },
                { "source", source ?? string.Empty },
                { "atUnixMs", atUnixMs },
                { "transferId", transferId ?? string.Empty },
                { "direction", direction },
                { "peerNode", peerNode ?? string.Empty },
                { "outcome", outcome },
                { "entityIds", entityIds ?? new long[0] },
                { "gridNames", gridNames ?? new string[0] },
                { "playerSteamIds", playerSteamIds ?? new string[0] },
                { "detail", detail }
            };
        }

        /// <summary>
        /// Any thread. Writes the marker in <paramref name="directory"/>, then
        /// publishes. Returns "published", "no-host" (no Commands host: the
        /// slot is absent), "already" (the marker exists) or "failed:..." (the
        /// publish threw; never rethrown). Never throws.
        /// </summary>
        public static string PublishOnce(string directory, Dictionary<string, object> fields)
        {
            try
            {
                if (!string.IsNullOrEmpty(directory))
                {
                    Directory.CreateDirectory(directory);
                    var marker = new Dictionary<string, object>
                    {
                        { "transferId", fields["transferId"] },
                        { "direction", fields["direction"] },
                        { "outcome", fields["outcome"] },
                        { "atUnixMs", fields["atUnixMs"] }
                    };
                    if (!StagingFiles.PublishExclusive(Path.Combine(directory, MarkerFile), new JavaScriptSerializer().Serialize(marker)))
                    {
                        return "already";
                    }
                }

                var publish = PublishOverride ?? AppDomain.CurrentDomain.GetData(Slot) as Action<IDictionary<string, object>>;
                if (publish == null)
                {
                    return "no-host";
                }

                publish(fields);
                return "published";
            }
            catch (Exception error)
            {
                return "failed:" + error.GetType().Name;
            }
        }

        /// <summary>The SDK's subscriber list slot (Heimdall.Sdk SdkWire.SubscribersSlot).</summary>
        public const string SubscribersSlot = "heimdall.sdk.v1.subscribers";

        /// <summary>
        /// Lab only (HEIMDALL_LAB_SDK_SUBSCRIBE=1): register a subscriber the way
        /// an SDK plugin does (the same shared list, created under the same
        /// lock as SdkWire.SharedList), which reports every <c>transfer</c>
        /// event the Commands host delivers. It proves publish, host queue,
        /// game-thread delivery and subscriber end to end, without a reference
        /// to the SDK. Returns false when the slot holds something else.
        /// </summary>
        public static bool LabSubscribe(Action<string, string[]> report)
        {
            var domain = AppDomain.CurrentDomain;
            List<Action<IDictionary<string, object>>> list;
            lock (domain)
            {
                var existing = domain.GetData(SubscribersSlot);
                list = existing as List<Action<IDictionary<string, object>>>;
                if (list == null && existing != null)
                {
                    return false;
                }

                if (list == null)
                {
                    list = new List<Action<IDictionary<string, object>>>();
                    domain.SetData(SubscribersSlot, list);
                }
            }

            Action<IDictionary<string, object>> subscriber = data =>
            {
                object kind;
                if (data == null || !data.TryGetValue("kind", out kind) || (kind as string) != KindTransfer)
                {
                    return;
                }

                report("lab-sdk-received", new[]
                {
                    "transferId", Text(data, "transferId"),
                    "direction", Text(data, "direction"),
                    "outcome", Text(data, "outcome"),
                    "source", Text(data, "source"),
                    "peerNode", Text(data, "peerNode"),
                    "entityIds", string.Join(",", Array.ConvertAll(data.ContainsKey("entityIds") && data["entityIds"] is long[] ? (long[])data["entityIds"] : new long[0], id => id.ToString(System.Globalization.CultureInfo.InvariantCulture))),
                    "gridNames", string.Join("|", data.ContainsKey("gridNames") && data["gridNames"] is string[] ? (string[])data["gridNames"] : new string[0]),
                    "detail", Text(data, "detail")
                });
            };
            lock (list)
            {
                list.Add(subscriber);
            }

            return true;
        }

        private static string Text(IDictionary<string, object> data, string key)
        {
            object value;
            return data.TryGetValue(key, out value) && value != null ? Convert.ToString(value, System.Globalization.CultureInfo.InvariantCulture) : string.Empty;
        }

        public static long NowUnixMs()
        {
            return (long)(DateTime.UtcNow - new DateTime(1970, 1, 1, 0, 0, 0, DateTimeKind.Utc)).TotalMilliseconds;
        }

        /// <summary>Reads a string array written by JavaScriptSerializer (an ArrayList or object[]).</summary>
        public static string[] Strings(object value)
        {
            var list = new List<string>();
            var items = value as System.Collections.IEnumerable;
            if (items == null || value is string)
            {
                return list.ToArray();
            }

            foreach (var item in items)
            {
                list.Add(item == null ? string.Empty : Convert.ToString(item, System.Globalization.CultureInfo.InvariantCulture));
            }

            return list.ToArray();
        }

        /// <summary>Reads decimal entity ids written as strings or numbers; unparseable items are skipped.</summary>
        public static long[] Longs(object value)
        {
            var list = new List<long>();
            foreach (var text in Strings(value))
            {
                long id;
                if (long.TryParse(text, System.Globalization.NumberStyles.AllowLeadingSign, System.Globalization.CultureInfo.InvariantCulture, out id))
                {
                    list.Add(id);
                }
            }

            return list.ToArray();
        }
    }
}
