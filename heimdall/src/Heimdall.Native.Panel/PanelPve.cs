using System;

namespace Heimdall.Native.Panel
{
    /// <summary>
    /// L7-07b: the PvE badge. L5-10's slot <c>heimdall.pve.v1.status</c>
    /// (<c>Func&lt;double, double, double, string&gt;</c>) answers <c>off</c>,
    /// <c>cluster</c>, <c>node</c> or <c>zone:&lt;id&gt;</c> for a world position
    /// on this node; Commands decides PvE and enforces it, the panel only shows it.
    /// Every panel answer carries <c>pve=</c> for where the player's character is
    /// now; with no character there is no position and no badge.
    /// </summary>
    public static class PveBadge
    {
        public const string Slot = "heimdall.pve.v1.status";

        /// <summary>The slot's answer as a meta value (off, cluster, node, zone:id), or null when it is not one.</summary>
        public static string Normalize(string answer)
        {
            if (answer == "off" || answer == "cluster" || answer == "node")
            {
                return answer;
            }

            if (answer != null && answer.StartsWith("zone:", StringComparison.Ordinal) && ZoneId(answer.Substring(5)))
            {
                return answer;
            }

            return null;
        }

        /// <summary>L5-10's zone IDs: [a-z0-9_-]{1,32}.</summary>
        public static bool ZoneId(string id)
        {
            if (string.IsNullOrEmpty(id) || id.Length > 32)
            {
                return false;
            }

            foreach (var c in id)
            {
                if (!(c >= 'a' && c <= 'z' || c >= '0' && c <= '9' || c == '_' || c == '-'))
                {
                    return false;
                }
            }

            return true;
        }

        /// <summary>The badge's words (the client has its own copy; these are for chat and tests).</summary>
        public static string Words(string pve)
        {
            switch (pve)
            {
                case "cluster": return "PvE: whole cluster";
                case "node": return "PvE: this server";
                case "off": return string.Empty;
                default: return pve != null && pve.StartsWith("zone:", StringComparison.Ordinal) ? "PvE zone: " + pve.Substring(5) : string.Empty;
            }
        }
    }
}
