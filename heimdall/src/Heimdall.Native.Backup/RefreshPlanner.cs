using System;
using System.Collections.Generic;
using System.Globalization;

namespace Heimdall.Native.Backup
{
    /// <summary>
    /// Block refresh on spawn (L2-12): the rules, decided without the engine so the
    /// offline tests run the same code as the server.
    ///
    /// Why: a block's saved inventory carries its own capacity (Volume, Mass,
    /// MaxItemCount), and Keen's MyInventory.Init / OnAddedToContainer use the saved
    /// value instead of the current block definition. A prefab, blueprint or archive
    /// made before a definition changed therefore spawns with the old capacity. On
    /// load Keen also clamps the items to that capacity (MyInventory.InitItems uses
    /// ComputeAmountThatFits), so a capacity that is too small silently drops items.
    ///
    /// The refresh rewrites each stale capacity in the grid's object builder to the
    /// definition's value before the grid is created, with one rule above all: never
    /// lose an item. A capacity is raised whenever the definition is bigger. It is
    /// lowered only if the saved contents still fit; otherwise it is kept and logged
    /// (overfill-kept) and tried again at the next entry.
    ///
    /// Swap rules (X becomes Y on spawn) are allowed only between blocks of the same
    /// object builder type, grid size, block size and mount points.
    ///
    /// Engine-free: plain doubles, no VRage types. C# 5.
    /// </summary>
    internal static class RefreshPlanner
    {
        internal const string SettingsSchema = "heimdall.refresh.settings/1";
        internal const string FixSchema = "heimdall.refresh.fix/1";
        internal const string SweepSchema = "heimdall.refresh.sweep/1";
        internal const string CatalogSchema = "heimdall.refresh.catalog/1";
        internal const int MaxSwapRules = 200;

        /// <summary>MyFixedPoint.MaxValue as a double: "no limit".</summary>
        internal const double Unlimited = 9.0e12;

        /// <summary>Capacities closer than this (one MyFixedPoint step) are equal.</summary>
        internal const double Epsilon = 0.000001;

        /// <summary>Every place a grid can enter the world, as the hook names it.</summary>
        internal static readonly string[] Sources =
        {
            "mes", "prefab", "encounter", "cargo-ship", "respawn-ship", "paste", "projector",
            "transfer", "restore", "fix-ship", "npc", "other", "world-load",
        };

        /// <summary>
        /// L2-21: is this grid entering the world a projector's hologram (a preview grid)? From
        /// the call stack's "Type.Method" names at MyCubeGrid.Init: the projector building its
        /// preview clipboard (MyProjectorClipboard, MyProjectorBase InitializeClipboard,
        /// ForceInitializeClipboard or SetNewBlueprint), and not a creative "spawn projection",
        /// which makes a real grid. A hologram is never refreshed: blocks welded from it are
        /// refreshed one by one (the projector source, OnBuildBlock).
        /// </summary>
        public static bool IsHologramCreation(IEnumerable<string> frames)
        {
            bool preview = false;
            foreach (string frame in frames)
            {
                if (frame == null) continue;
                if (frame.IndexOf("SpawnProjection", StringComparison.Ordinal) >= 0) return false;
                if (frame.IndexOf("MyProjectorClipboard", StringComparison.Ordinal) >= 0) preview = true;
                else if (frame.IndexOf("MyProjector", StringComparison.Ordinal) >= 0
                    && (frame.IndexOf("Clipboard", StringComparison.Ordinal) >= 0 || frame.IndexOf("SetNewBlueprint", StringComparison.Ordinal) >= 0)) preview = true;
            }

            return preview;
        }

        /// <summary>The source name the hook gives a hologram: counted as skipped, never refreshed.</summary>
        public const string HologramSource = "hologram";

        /// <summary>Swaps never apply to these unless a rule names them: a restore or a
        /// transfer brings back the player's own grid as it was.</summary>
        internal static readonly string[] FaithfulSources = { "restore", "transfer", "fix-ship", "world-load" };

        internal sealed class SwapRule
        {
            public string From;
            public string To;
            public List<string> Sources;

            public bool AppliesTo(string source)
            {
                if (Sources != null) return Sources.Contains(source);
                return Array.IndexOf(FaithfulSources, source) < 0;
            }
        }

        internal sealed class Settings
        {
            public bool Enabled;

            /// <summary>"preview": log what would change, change nothing. "apply".</summary>
            public string Mode = "preview";

            public bool RefreshInventories = true;
            public readonly Dictionary<string, bool> SourceOn = new Dictionary<string, bool>(StringComparer.Ordinal);
            public readonly List<SwapRule> Swaps = new List<SwapRule>();
            public long Revision;

            public Settings()
            {
                foreach (string s in Sources) SourceOn[s] = s != "world-load";
            }

            public bool Applies
            {
                get { return Enabled && Mode == "apply"; }
            }

            public bool Watches(string source)
            {
                bool on;
                return Enabled && SourceOn.TryGetValue(source ?? "other", out on) && on;
            }

            internal static Settings From(Dictionary<string, object> d, List<string> refused)
            {
                var s = new Settings();
                if (d == null) return s;
                s.Enabled = TerrainPlanner.Flag(d, "enabled", false);
                string mode = Vault.Str(d, "mode");
                s.Mode = mode == "apply" ? "apply" : "preview";
                s.RefreshInventories = TerrainPlanner.Flag(d, "refreshInventories", true);
                s.Revision = (long)TerrainPlanner.Num(d, "revision", 0);
                var sources = d.ContainsKey("sources") ? d["sources"] as Dictionary<string, object> : null;
                if (sources != null)
                {
                    foreach (KeyValuePair<string, object> pair in sources)
                    {
                        if (Array.IndexOf(Sources, pair.Key) < 0)
                        {
                            if (refused != null) refused.Add("source:" + pair.Key);
                            continue;
                        }

                        if (pair.Value is bool) s.SourceOn[pair.Key] = (bool)pair.Value;
                    }
                }

                foreach (Dictionary<string, object> rule in Vault.List(d, "swaps"))
                {
                    if (s.Swaps.Count >= MaxSwapRules)
                    {
                        if (refused != null) refused.Add("swaps:too-many");
                        break;
                    }

                    string from = Vault.Str(rule, "from");
                    string to = Vault.Str(rule, "to");
                    if (!IsBlockId(from) || !IsBlockId(to))
                    {
                        if (refused != null) refused.Add("swap:" + from + "->" + to + ":invalid-id");
                        continue;
                    }

                    List<string> only = null;
                    if (rule.ContainsKey("sources") && rule["sources"] is System.Collections.IEnumerable && !(rule["sources"] is string))
                    {
                        only = new List<string>();
                        foreach (object o in (System.Collections.IEnumerable)rule["sources"])
                        {
                            string name = Convert.ToString(o, CultureInfo.InvariantCulture);
                            if (Array.IndexOf(Sources, name) >= 0) only.Add(name);
                        }
                    }

                    s.Swaps.Add(new SwapRule { From = from, To = to, Sources = only });
                }

                return s;
            }

            internal Dictionary<string, object> ToDictionary()
            {
                var sources = new Dictionary<string, object>();
                foreach (KeyValuePair<string, bool> pair in SourceOn) sources[pair.Key] = pair.Value;
                var swaps = new List<object>();
                foreach (SwapRule rule in Swaps)
                {
                    var row = new Dictionary<string, object> { { "from", rule.From }, { "to", rule.To } };
                    if (rule.Sources != null) row["sources"] = rule.Sources.ToArray();
                    swaps.Add(row);
                }

                return new Dictionary<string, object>
                {
                    { "schema", SettingsSchema }, { "enabled", Enabled }, { "mode", Mode }, { "refreshInventories", RefreshInventories },
                    { "revision", Revision }, { "sources", sources }, { "swaps", swaps },
                };
            }
        }

        /// <summary>"MyObjectBuilder_CargoContainer/LargeBlockSmallContainer" or "CargoContainer/…".</summary>
        internal static bool IsBlockId(string id)
        {
            if (string.IsNullOrEmpty(id) || id.Length > 200) return false;
            int slash = id.IndexOf('/');
            if (slash <= 0 || slash != id.LastIndexOf('/')) return false;
            foreach (char c in id)
            {
                if (char.IsControl(c)) return false;
            }

            return true;
        }

        /// <summary>The type part without the MyObjectBuilder_ prefix, so both spellings match.</summary>
        internal static string NormalizeId(string id)
        {
            if (id == null) return null;
            const string prefix = "MyObjectBuilder_";
            return id.StartsWith(prefix, StringComparison.Ordinal) ? id.Substring(prefix.Length) : id;
        }

        // ------------------------------------------------------------------
        // Inventory capacity
        // ------------------------------------------------------------------

        internal sealed class Capacity
        {
            public double Volume = Unlimited;
            public double Mass = Unlimited;
            public long Items = int.MaxValue;
        }

        internal sealed class Content
        {
            public double Volume;
            public double Mass;
            public long Entries;
        }

        internal sealed class FieldChange
        {
            public string Field;
            public double From;
            public double To;

            /// <summary>raise, lower, overfill-kept.</summary>
            public string Action;
        }

        internal sealed class InventoryDecision
        {
            /// <summary>unchanged, fixed, overfill-kept, partly-fixed.</summary>
            public string Outcome = "unchanged";

            public readonly List<FieldChange> Changes = new List<FieldChange>();
            public double? NewVolume;
            public double? NewMass;
            public long? NewItems;

            public bool Changed
            {
                get { return NewVolume.HasValue || NewMass.HasValue || NewItems.HasValue; }
            }

            public bool Overfill
            {
                get
                {
                    foreach (FieldChange c in Changes)
                    {
                        if (c.Action == "overfill-kept") return true;
                    }

                    return false;
                }
            }
        }

        /// <summary>
        /// One saved inventory against its definition. A null saved value means Keen
        /// already uses the definition (nothing to do). <paramref name="multiplier"/> is
        /// the world's BlocksInventorySizeMultiplier: Keen's effective capacity is the
        /// stored value times it, and the contents must fit the effective capacity.
        /// </summary>
        internal static InventoryDecision DecideInventory(double? storedVolume, double? storedMass, long? storedItems, Capacity definition, Content content, double multiplier)
        {
            var d = new InventoryDecision();
            if (definition == null) return d;
            if (content == null) content = new Content();
            if (double.IsNaN(multiplier) || multiplier <= 0) multiplier = 1;

            double? v = Field(d, "volume", storedVolume, definition.Volume, content.Volume, multiplier);
            if (v.HasValue) d.NewVolume = v;
            double? m = Field(d, "mass", storedMass, definition.Mass, content.Mass, multiplier);
            if (m.HasValue) d.NewMass = m;
            double? n = Field(d, "maxItemCount", storedItems.HasValue ? (double?)storedItems.Value : null, definition.Items, content.Entries, multiplier);
            if (n.HasValue) d.NewItems = (long)Math.Round(n.Value);

            if (d.Changes.Count == 0) d.Outcome = "unchanged";
            else if (!d.Overfill) d.Outcome = "fixed";
            else d.Outcome = d.Changed ? "partly-fixed" : "overfill-kept";
            return d;
        }

        private static double? Field(InventoryDecision d, string name, double? stored, double definition, double content, double multiplier)
        {
            if (!stored.HasValue) return null;
            double s = stored.Value;
            if (Same(s, definition)) return null;
            if (s < definition)
            {
                d.Changes.Add(new FieldChange { Field = name, From = s, To = definition, Action = "raise" });
                return definition;
            }

            // Lower only if what is inside still fits; Keen would drop the rest on load.
            double effective = definition >= Unlimited ? Unlimited : definition * Math.Min(1.0, multiplier);
            if (content <= effective + Epsilon)
            {
                d.Changes.Add(new FieldChange { Field = name, From = s, To = definition, Action = "lower" });
                return definition;
            }

            d.Changes.Add(new FieldChange { Field = name, From = s, To = definition, Action = "overfill-kept" });
            return null;
        }

        internal static bool Same(double a, double b)
        {
            if (a >= Unlimited && b >= Unlimited) return true;
            return Math.Abs(a - b) <= Epsilon * Math.Max(1.0, Math.Max(Math.Abs(a), Math.Abs(b)));
        }

        // ------------------------------------------------------------------
        // Swap rules
        // ------------------------------------------------------------------

        internal sealed class BlockInfo
        {
            public string Id;
            public string TypeId;
            public string CubeSize;
            public int[] Size;
            public string MountKey;
            public bool Public = true;
            public string DisplayName;
        }

        /// <summary>Null when X may become Y, else why not.</summary>
        internal static string SwapCheck(BlockInfo from, BlockInfo to)
        {
            if (from == null) return "from-unknown";
            if (to == null) return "to-unknown";
            if (NormalizeId(from.Id) == NormalizeId(to.Id)) return "same-block";
            if (NormalizeId(from.TypeId) != NormalizeId(to.TypeId)) return "type-differs";
            if (from.CubeSize != to.CubeSize) return "grid-size-differs";
            if (from.Size == null || to.Size == null || from.Size.Length != 3 || to.Size.Length != 3 ||
                from.Size[0] != to.Size[0] || from.Size[1] != to.Size[1] || from.Size[2] != to.Size[2])
            {
                return "block-size-differs";
            }

            if (from.MountKey == null || from.MountKey != to.MountKey) return "mount-points-differ";
            return null;
        }

        /// <summary>
        /// Every rule checked against the catalog. A rule that fails, or chains (its
        /// target is another rule's source), or repeats a source, is refused.
        /// </summary>
        internal static List<Dictionary<string, object>> CheckSwaps(List<SwapRule> rules, Dictionary<string, BlockInfo> catalog, out List<SwapRule> accepted)
        {
            accepted = new List<SwapRule>();
            var verdicts = new List<Dictionary<string, object>>();
            var froms = new HashSet<string>(StringComparer.Ordinal);
            foreach (SwapRule rule in rules) froms.Add(NormalizeId(rule.From));
            var seen = new HashSet<string>(StringComparer.Ordinal);
            foreach (SwapRule rule in rules)
            {
                BlockInfo from, to;
                catalog.TryGetValue(NormalizeId(rule.From), out from);
                catalog.TryGetValue(NormalizeId(rule.To), out to);
                string why = SwapCheck(from, to);
                if (why == null && froms.Contains(NormalizeId(rule.To))) why = "chained";
                if (why == null && !seen.Add(NormalizeId(rule.From))) why = "duplicate-from";
                if (why == null && to != null && !to.Public) why = "to-not-public";
                verdicts.Add(new Dictionary<string, object> { { "from", rule.From }, { "to", rule.To }, { "accepted", why == null }, { "reason", why } });
                if (why == null) accepted.Add(rule);
            }

            return verdicts;
        }

        /// <summary>The rule for a block in this source, if any.</summary>
        internal static SwapRule SwapFor(List<SwapRule> rules, string blockId, string source)
        {
            if (rules == null) return null;
            string id = NormalizeId(blockId);
            foreach (SwapRule rule in rules)
            {
                if (NormalizeId(rule.From) == id && rule.AppliesTo(source)) return rule;
            }

            return null;
        }

        /// <summary>A stable key for a definition's mount points (order-free, rounded).</summary>
        internal static string MountKey(List<double[]> points)
        {
            var parts = new List<string>();
            foreach (double[] p in points)
            {
                // normal x y z, start x y z, end x y z, exclusion, properties, enabled
                var sb = new System.Text.StringBuilder();
                for (int i = 0; i < p.Length; i++)
                {
                    if (i > 0) sb.Append(',');
                    sb.Append(Math.Round(p[i], 3).ToString("R", CultureInfo.InvariantCulture));
                }

                parts.Add(sb.ToString());
            }

            parts.Sort(StringComparer.Ordinal);
            return parts.Count + ":" + string.Join(";", parts.ToArray());
        }

        // ------------------------------------------------------------------
        // Log rows
        // ------------------------------------------------------------------

        internal static Dictionary<string, object> ChangeRow(FieldChange c)
        {
            return new Dictionary<string, object> { { "field", c.Field }, { "from", Num(c.From) }, { "to", Num(c.To) }, { "action", c.Action } };
        }

        /// <summary>Unlimited prints as null so the JSON stays readable.</summary>
        internal static object Num(double v)
        {
            if (v >= Unlimited) return null;
            return Math.Round(v, 6);
        }
    }
}
