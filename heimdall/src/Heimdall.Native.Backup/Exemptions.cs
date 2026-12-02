using System;
using System.Collections.Generic;

namespace Heimdall.Native.Backup
{
    /// <summary>One live grid as the exemption check sees it (engine-free).</summary>
    internal sealed class ExemptionMember
    {
        public string GridId;
        /// <summary>The grid's DisplayName; null when it could not be read.</summary>
        public string Name;
        /// <summary>The big owners' NPC faction tags; null when they could not be read.</summary>
        public List<string> FactionTags;
        /// <summary>L2-28: the grid's owner kind is "npc". Only an NPC grid can be exempt.</summary>
        public bool Npc;
    }

    /// <summary>
    /// L2-26 (BACKUP-SCHEDULES.md section 7): a cleanup policy's exemption lists, checked
    /// again on the node right before acting, since a grid can be renamed or change hands
    /// between the plan and the action. Engine-free; the same rule as the Controller's
    /// <c>cleanup::exemption_hold</c> and <c>grid_name_matches</c>.
    /// </summary>
    internal static class Exemptions
    {
        /// <summary>
        /// "*" matches any run of characters (also none), "?" exactly one; nothing else is
        /// special. Case-insensitive, on the whole name.
        /// </summary>
        internal static bool Matches(string pattern, string name)
        {
            if (pattern == null || name == null) return false;
            string p = pattern.ToLowerInvariant();
            string n = name.ToLowerInvariant();
            int pi = 0, ni = 0, starP = -1, starN = 0;
            while (ni < n.Length)
            {
                if (pi < p.Length && (p[pi] == '?' || (p[pi] != '*' && p[pi] == n[ni])))
                {
                    pi++;
                    ni++;
                }
                else if (pi < p.Length && p[pi] == '*')
                {
                    starP = pi;
                    starN = ni;
                    pi++;
                }
                else if (starP >= 0)
                {
                    pi = starP + 1;
                    starN++;
                    ni = starN;
                }
                else
                {
                    return false;
                }
            }

            while (pi < p.Length && p[pi] == '*') pi++;
            return pi == p.Length;
        }

        /// <summary>
        /// The reason the group may not be acted on, or null. "exempt-faction" or
        /// "exempt-grid-name" for a match (matches first), then "exemption-unknown" when a
        /// list is in force and a member's field could not be read: when in doubt, do nothing.
        /// </summary>
        internal static string Hold(List<string> exemptFactions, List<string> exemptGridNames, List<ExemptionMember> members, out string member, out string detail)
        {
            member = null;
            detail = null;
            bool factions = exemptFactions != null && exemptFactions.Count > 0;
            bool names = exemptGridNames != null && exemptGridNames.Count > 0;
            if (!factions && !names) return null;
            // L2-28 (L9-13 #7, #8): a player names their own grids and can join any player
            // faction, so only an NPC-owned grid can be exempt; a player's never shields anything.
            foreach (ExemptionMember m in members)
            {
                if (!m.Npc) continue;
                if (factions && m.FactionTags != null)
                {
                    foreach (string tag in m.FactionTags)
                    {
                        foreach (string exempt in exemptFactions)
                        {
                            if (tag != null && string.Equals(tag.ToLowerInvariant(), exempt.ToLowerInvariant(), StringComparison.Ordinal))
                            {
                                member = m.GridId;
                                detail = tag;
                                return "exempt-faction";
                            }
                        }
                    }
                }

                if (names && m.Name != null)
                {
                    foreach (string pattern in exemptGridNames)
                    {
                        if (Matches(pattern, m.Name))
                        {
                            member = m.GridId;
                            detail = pattern;
                            return "exempt-grid-name";
                        }
                    }
                }
            }

            foreach (ExemptionMember m in members)
            {
                if (!m.Npc) continue;
                if ((factions && m.FactionTags == null) || (names && m.Name == null))
                {
                    member = m.GridId;
                    detail = factions && m.FactionTags == null ? "factionTags" : "name";
                    return "exemption-unknown";
                }
            }

            return null;
        }
    }
}
