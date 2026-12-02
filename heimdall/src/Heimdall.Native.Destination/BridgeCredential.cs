using System;
using System.Collections.Generic;
using System.Globalization;
using System.Text;
using System.Web.Script.Serialization;

namespace Heimdall.Native.Destination
{
    /// <summary>
    /// The per-boot bridge file the host writes before launching Keen
    /// (heimdall.bridge-credential.v1, see heimdall/BRIDGE-CHANNEL.md). It binds
    /// this process to one enrolled {cluster, node, world, session}. It is read
    /// once at Init. Anything absent or malformed leaves the plugin read-only.
    /// No engine references: compiled as shipped by verification/Test-BridgeClient.ps1.
    /// </summary>
    public sealed class BridgeCredential
    {
        public const string SchemaName = "heimdall.bridge-credential.v1";
        public const long MaxFileBytes = 4096;

        public const string ReasonMissing = "bridge-file-missing";
        public const string ReasonMalformed = "bridge-file-malformed";
        public const string ReasonSchema = "bridge-file-schema";
        public const string ReasonField = "bridge-file-field";
        public const string ReasonController = "bridge-controller-not-loopback";

        private static readonly string[] Fields =
        {
            "schema", "controller", "cluster", "node", "world", "session", "sequence", "credential"
        };

        public string Controller { get; private set; }
        public string Cluster { get; private set; }
        public string Node { get; private set; }
        public string World { get; private set; }
        public string Session { get; private set; }
        public string Sequence { get; private set; }

        /// <summary>The bearer secret. Never written to a report.</summary>
        public string Credential { get; private set; }

        public string AuthorizationHeader
        {
            get { return "Bearer " + Credential; }
        }

        public static BridgeCredential Load(string path, out string reason)
        {
            reason = null;
            if (string.IsNullOrEmpty(path))
            {
                reason = ReasonMissing;
                return null;
            }

            string readReason;
            var bytes = StagingFiles.ReadCapped(path, MaxFileBytes, out readReason);
            if (bytes == null)
            {
                reason = readReason == StagingFiles.ReasonMissing ? ReasonMissing : ReasonMalformed;
                return null;
            }

            try
            {
                return Parse(new UTF8Encoding(false, true).GetString(bytes), out reason);
            }
            catch (Exception)
            {
                reason = ReasonMalformed;
                return null;
            }
        }

        public static BridgeCredential Parse(string json, out string reason)
        {
            reason = null;
            Dictionary<string, object> data;
            try
            {
                data = new JavaScriptSerializer().Deserialize<Dictionary<string, object>>(json);
            }
            catch (Exception)
            {
                reason = ReasonMalformed;
                return null;
            }

            if (data == null)
            {
                reason = ReasonMalformed;
                return null;
            }

            foreach (var key in data.Keys)
            {
                if (Array.IndexOf(Fields, key) < 0)
                {
                    reason = ReasonField;
                    return null;
                }
            }

            if (Text(data, "schema") != SchemaName)
            {
                reason = ReasonSchema;
                return null;
            }

            var credential = new BridgeCredential
            {
                Controller = Text(data, "controller").TrimEnd('/'),
                Cluster = Text(data, "cluster"),
                Node = Text(data, "node"),
                World = Text(data, "world"),
                Session = Text(data, "session"),
                Sequence = Text(data, "sequence"),
                Credential = Text(data, "credential")
            };
            if (!TransferWire.IsHexId(credential.Cluster) || !TransferWire.IsHexId(credential.World) ||
                !TransferWire.IsHexId(credential.Session) || !TransferWire.IsNode(credential.Node) ||
                !TransferWire.IsDecimal(credential.Sequence) || !TransferWire.IsHex(credential.Credential, 64))
            {
                reason = ReasonField;
                return null;
            }

            if (!IsLoopbackController(credential.Controller))
            {
                reason = ReasonController;
                return null;
            }

            return credential;
        }

        /// <summary>Only http://127.0.0.1:port, http://localhost:port or http://[::1]:port.</summary>
        public static bool IsLoopbackController(string value)
        {
            if (string.IsNullOrEmpty(value))
            {
                return false;
            }

            foreach (var prefix in new[] { "http://127.0.0.1:", "http://localhost:", "http://[::1]:" })
            {
                if (value.StartsWith(prefix, StringComparison.Ordinal))
                {
                    int port;
                    var rest = value.Substring(prefix.Length);
                    return rest.Length > 0 && rest.Length <= 5 && TransferWire.IsDecimal(rest) &&
                           int.TryParse(rest, NumberStyles.None, CultureInfo.InvariantCulture, out port) &&
                           port > 0 && port < 65536;
                }
            }

            return false;
        }

        private static string Text(Dictionary<string, object> data, string key)
        {
            object value;
            return data.TryGetValue(key, out value) && value is string ? (string)value : string.Empty;
        }
    }
}
