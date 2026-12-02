using System;
using System.Collections.Generic;
using System.Globalization;
using System.Text;

namespace Heimdall.Native.Registry
{
    /// <summary>One faction as the registry and the mirror see it: by tag, members by Steam ID.</summary>
    public sealed class FactionState
    {
        public long Id;
        public long Revision;
        public string Tag = string.Empty;
        public string Name = string.Empty;
        public string Description = string.Empty;
        public string PrivateInfo = string.Empty;
        public bool OpenJoin;

        /// <summary>Steam ID (decimal) to rank: founder, leader, member or applicant.</summary>
        public readonly SortedDictionary<string, string> Members = new SortedDictionary<string, string>(StringComparer.Ordinal);

        public string Founder
        {
            get
            {
                foreach (var member in Members)
                {
                    if (member.Value == "founder")
                    {
                        return member.Key;
                    }
                }

                return null;
            }
        }

        public bool SameContent(FactionState other)
        {
            return other != null && Tag == other.Tag && Name == other.Name && Description == other.Description
                && PrivateInfo == other.PrivateInfo && OpenJoin == other.OpenJoin && SameMembers(other);
        }

        public bool SameFields(FactionState other)
        {
            return Tag == other.Tag && Name == other.Name && Description == other.Description
                && PrivateInfo == other.PrivateInfo && OpenJoin == other.OpenJoin;
        }

        private bool SameMembers(FactionState other)
        {
            if (Members.Count != other.Members.Count)
            {
                return false;
            }

            foreach (var member in Members)
            {
                string rank;
                if (!other.Members.TryGetValue(member.Key, out rank) || rank != member.Value)
                {
                    return false;
                }
            }

            return true;
        }
    }

    /// <summary>The mirrored part of a world: player factions by tag and the relations between them.</summary>
    public sealed class ClusterState
    {
        public long Sequence;
        public readonly SortedDictionary<string, FactionState> ByTag = new SortedDictionary<string, FactionState>(StringComparer.Ordinal);

        /// <summary>"TAGA|TAGB" (ordinal order) to war or friends; a missing pair is peace.</summary>
        public readonly SortedDictionary<string, string> Relations = new SortedDictionary<string, string>(StringComparer.Ordinal);

        public static string PairKey(string a, string b)
        {
            return string.CompareOrdinal(a, b) < 0 ? a + "|" + b : b + "|" + a;
        }

        public string Relation(string a, string b)
        {
            string state;
            return Relations.TryGetValue(PairKey(a, b), out state) ? state : "peace";
        }

        /// <summary>Canonical text of the content (no IDs, revisions or sequence), for comparison and reports.</summary>
        public string Describe()
        {
            var text = new StringBuilder();
            foreach (var faction in ByTag.Values)
            {
                text.Append(faction.Tag).Append('{').Append(faction.Name).Append('|').Append(faction.Description.Length)
                    .Append('|').Append(faction.PrivateInfo.Length).Append('|').Append(faction.OpenJoin ? "open" : "closed");
                foreach (var member in faction.Members)
                {
                    text.Append(';').Append(member.Key).Append('=').Append(member.Value);
                }

                text.Append('}');
            }

            foreach (var relation in Relations)
            {
                if (relation.Value != "peace")
                {
                    text.Append('[').Append(relation.Key).Append('=').Append(relation.Value).Append(']');
                }
            }

            return text.ToString();
        }

        public bool SameContent(ClusterState other)
        {
            return other != null && Describe() == other.Describe()
                && DescriptionsMatch(other);
        }

        private bool DescriptionsMatch(ClusterState other)
        {
            foreach (var faction in ByTag.Values)
            {
                FactionState theirs;
                if (!other.ByTag.TryGetValue(faction.Tag, out theirs) || !faction.SameContent(theirs))
                {
                    return false;
                }
            }

            return true;
        }

        /// <summary>Parse <c>GET /v1/factions</c> (changed: true). Returns null for anything malformed.</summary>
        public static ClusterState FromSnapshot(Dictionary<string, object> json)
        {
            if (json == null)
            {
                return null;
            }

            try
            {
                var state = new ClusterState { Sequence = Long(json, "sequence") };
                var byId = new Dictionary<long, string>();
                object factions;
                if (json.TryGetValue("factions", out factions) && factions is System.Collections.IEnumerable)
                {
                    foreach (var item in (System.Collections.IEnumerable)factions)
                    {
                        var row = item as Dictionary<string, object>;
                        if (row == null)
                        {
                            return null;
                        }

                        var faction = new FactionState
                        {
                            Id = Long(row, "id"),
                            Revision = Long(row, "revision"),
                            Tag = Text(row, "tag"),
                            Name = Text(row, "name"),
                            Description = Text(row, "description"),
                            PrivateInfo = Text(row, "privateInfo"),
                            OpenJoin = Flag(row, "openJoin"),
                        };
                        object members;
                        if (row.TryGetValue("members", out members) && members is System.Collections.IEnumerable)
                        {
                            foreach (var entry in (System.Collections.IEnumerable)members)
                            {
                                var member = entry as Dictionary<string, object>;
                                if (member == null)
                                {
                                    return null;
                                }

                                faction.Members[Text(member, "steam")] = Text(member, "rank");
                            }
                        }

                        state.ByTag[faction.Tag] = faction;
                        byId[faction.Id] = faction.Tag;
                    }
                }

                object relations;
                if (json.TryGetValue("relations", out relations) && relations is System.Collections.IEnumerable)
                {
                    foreach (var item in (System.Collections.IEnumerable)relations)
                    {
                        var row = item as Dictionary<string, object>;
                        string a, b;
                        if (row == null || !byId.TryGetValue(Long(row, "a"), out a) || !byId.TryGetValue(Long(row, "b"), out b))
                        {
                            continue;
                        }

                        var relation = Text(row, "state");
                        if (relation != "peace")
                        {
                            state.Relations[PairKey(a, b)] = relation;
                        }
                    }
                }

                return state;
            }
            catch (FormatException)
            {
                return null;
            }
            catch (InvalidCastException)
            {
                return null;
            }
        }

        private static string Text(Dictionary<string, object> row, string key)
        {
            object value;
            return row.TryGetValue(key, out value) && value != null ? Convert.ToString(value, CultureInfo.InvariantCulture) : string.Empty;
        }

        private static long Long(Dictionary<string, object> row, string key)
        {
            var text = Text(row, key);
            return text.Length == 0 ? 0 : long.Parse(text, NumberStyles.Integer, CultureInfo.InvariantCulture);
        }

        private static bool Flag(Dictionary<string, object> row, string key)
        {
            object value;
            return row.TryGetValue(key, out value) && value is bool && (bool)value;
        }
    }

    /// <summary>One change a node sends the Controller. Revisions are resolved when it runs.</summary>
    public sealed class RegistryOp
    {
        public string Kind; // create, update, delete, put-member, remove-member, relation
        public string Tag;
        public string Other; // relation: the other tag
        public string Steam;
        public string Rank;
        public string State; // relation state
        public FactionState Fields;

        public override string ToString()
        {
            return Kind + ":" + Tag + (Other != null ? "/" + Other : string.Empty) + (Steam != null ? "/" + Steam : string.Empty)
                + (Rank != null ? "=" + Rank : string.Empty) + (State != null ? "=" + State : string.Empty);
        }
    }

    public static class FactionDiff
    {
        /// <summary>
        /// The changes made locally since <paramref name="baseline"/> (the local
        /// state when it last matched the registry), as Controller operations in
        /// a safe order: removals before additions, a new faction before its
        /// members. A founder change is not expressible (the registry keeps one
        /// founder); it comes back as <c>unsupported</c> and the node re-syncs.
        /// </summary>
        public static List<RegistryOp> LocalChanges(ClusterState baseline, ClusterState local, out string unsupported)
        {
            unsupported = null;
            // Removals first (a player who moved must leave before joining),
            // then new and edited factions, then member puts, then relations.
            var removals = new List<RegistryOp>();
            var ops = new List<RegistryOp>();
            var puts = new List<RegistryOp>();
            foreach (var faction in baseline.ByTag.Values)
            {
                if (!local.ByTag.ContainsKey(faction.Tag))
                {
                    removals.Add(new RegistryOp { Kind = "delete", Tag = faction.Tag });
                }
            }

            foreach (var mine in local.ByTag.Values)
            {
                FactionState before;
                if (!baseline.ByTag.TryGetValue(mine.Tag, out before))
                {
                    if (mine.Founder == null)
                    {
                        unsupported = "no-founder:" + mine.Tag;
                        continue;
                    }

                    ops.Add(new RegistryOp { Kind = "create", Tag = mine.Tag, Steam = mine.Founder, Fields = mine });
                    foreach (var member in mine.Members)
                    {
                        if (member.Value != "founder")
                        {
                            puts.Add(new RegistryOp { Kind = "put-member", Tag = mine.Tag, Steam = member.Key, Rank = member.Value });
                        }
                    }

                    continue;
                }

                if (before.Founder != mine.Founder)
                {
                    unsupported = "founder-change:" + mine.Tag;
                    continue;
                }

                if (!before.SameFields(mine))
                {
                    ops.Add(new RegistryOp { Kind = "update", Tag = mine.Tag, Fields = mine });
                }

                foreach (var member in before.Members)
                {
                    if (!mine.Members.ContainsKey(member.Key))
                    {
                        removals.Add(new RegistryOp { Kind = "remove-member", Tag = mine.Tag, Steam = member.Key });
                    }
                }

                foreach (var member in mine.Members)
                {
                    string rank;
                    if (!before.Members.TryGetValue(member.Key, out rank) || rank != member.Value)
                    {
                        puts.Add(new RegistryOp { Kind = "put-member", Tag = mine.Tag, Steam = member.Key, Rank = member.Value });
                    }
                }
            }

            removals.AddRange(ops);
            removals.AddRange(puts);
            ops = removals;
            var pairs = new SortedSet<string>(StringComparer.Ordinal);
            foreach (var key in baseline.Relations.Keys)
            {
                pairs.Add(key);
            }

            foreach (var key in local.Relations.Keys)
            {
                pairs.Add(key);
            }

            foreach (var key in pairs)
            {
                var split = key.Split('|');
                if (!local.ByTag.ContainsKey(split[0]) || !local.ByTag.ContainsKey(split[1]))
                {
                    continue;
                }

                var was = baseline.Relation(split[0], split[1]);
                var now = local.Relation(split[0], split[1]);
                if (was != now)
                {
                    ops.Add(new RegistryOp { Kind = "relation", Tag = split[0], Other = split[1], State = now });
                }
            }

            return ops;
        }
    }
}
