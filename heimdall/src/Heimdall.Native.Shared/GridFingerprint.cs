using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Globalization;
using System.IO;
using System.Security.Cryptography;
using System.Text;

namespace Heimdall.Native.Shared
{
    /// <summary>
    /// Versioned grid fingerprint. It answers three different questions with
    /// three different digests, so no caller has to guess which one a hash means:
    ///
    ///   identity  — is this the same logical grid?        (survives remap, rebuild, damage)
    ///   payload   — are these exactly the archived bytes?  (changes on any byte, including ids)
    ///   structure — is this grid built the same way?       (survives remap and world moves,
    ///                                                       rejects any changed block)
    ///
    /// The include/exclude lists below are the contract. Changing what a digest
    /// covers, or how a value is formatted, requires bumping <see cref="Version"/>
    /// and the matching scheme string; digests of different versions never compare.
    /// </summary>
    public static class GridFingerprint
    {
        public const int Version = 1;

        public const string IdentityScheme = "heimdall.grid.identity/1";
        public const string StructureScheme = "heimdall.grid.structure/1";
        public const string PayloadScheme = "heimdall.grid.payload/1";

        public static readonly string[] IdentityIncludes =
        {
            "the Heimdall-minted logical group id (empty when the group has none)",
            "the sorted set of Heimdall-minted logical grid ids of every member",
        };

        public static readonly string[] IdentityExcludes =
        {
            "engine entity ids of grids and blocks (remapped on paste, restore and transfer)",
            "world position and orientation",
            "every block, name, owner and cargo value (a grid stays the same grid when it is rebuilt, renamed, damaged or looted)",
        };

        public static readonly string[] PayloadIncludes =
        {
            "every byte of the archived payload exactly as stored (SHA-256)",
        };

        public static readonly string[] PayloadExcludes =
        {
            "nothing: entity ids, positions, names and simulation state all change it, so it only proves the archive is intact, never that two grids match",
        };

        public static readonly string[] StructureIncludes =
        {
            "member count, and per member grid: size (Large/Small), static flag, block count",
            "per block: definition type id (prefix-normalized) and subtype",
            "per block: minimum cell in grid coordinates and orientation (forward, up)",
            "per block: colour mask HSV (4 decimals) and skin subtype",
            "per block: canonical owner key and share mode",
            "per block: integrity and build ratios (3 decimals): damage and construction state",
            "mechanical and connector links (rotor/piston/hinge base<->top, connector partner) as target grid + cell, or 'external'",
            "cargo per block and inventory index: item type/subtype with summed raw amount (stack layout ignored)",
        };

        public static readonly string[] StructureExcludes =
        {
            "engine entity ids of grids, blocks and link targets",
            "world position, world orientation and velocity of every member",
            "relative pose of subgrids (rotor angle and piston extension drift while loaded; topology is covered by links)",
            "grid display name, block custom names, custom data, terminal settings, toolbars and PB scripts (covered by the payload digest)",
            "inventories of blocks whose contents change on their own: " + string.Join(", ", VolatileInventoryTypesList()),
            "simulation state: power, gas fill, battery charge, timers, production queues",
            "member order and block order as the engine returned them",
        };

        /// <summary>Block types whose inventories are simulation state, not owned content.</summary>
        public static readonly string[] VolatileInventoryTypes = VolatileInventoryTypesList();

        private static string[] VolatileInventoryTypesList()
        {
            return new[]
            {
                "Reactor", "OxygenGenerator", "OxygenTank", "HydrogenEngine", "Refinery", "Assembler",
                "SurvivalKit", "Drill", "ShipGrinder", "ShipWelder",
            };
        }

        // --------------------------------------------------------------
        // Identity
        // --------------------------------------------------------------

        /// <summary>
        /// The identity digest, or null when any member has no logical id yet.
        /// A null identity means "unassigned", never "matches".
        /// </summary>
        public static string Identity(GridGroupShape group)
        {
            if (group == null) throw new ArgumentNullException("group");
            if (group.Grids.Count == 0) return null;

            var ids = new List<string>(group.Grids.Count);
            foreach (GridShape grid in group.Grids)
            {
                if (grid == null || string.IsNullOrEmpty(grid.LogicalGridId)) return null;
                ids.Add(Escape(grid.LogicalGridId));
            }

            ids.Sort(StringComparer.Ordinal);
            var text = new StringBuilder(IdentityScheme);
            text.Append("\ngroup=").Append(Escape(group.LogicalGroupId ?? string.Empty));
            foreach (string id in ids) text.Append("\ngrid=").Append(id);
            return Sha256Hex(Utf8(text.ToString()));
        }

        /// <summary>A fresh logical id for a grid or group that has none.</summary>
        public static string MintLogicalId()
        {
            return Guid.NewGuid().ToString("N");
        }

        // --------------------------------------------------------------
        // Payload
        // --------------------------------------------------------------

        public static string Payload(byte[] payload)
        {
            if (payload == null) throw new ArgumentNullException("payload");
            return Sha256Hex(payload);
        }

        public static string PayloadOfFile(string path)
        {
            using (var stream = new FileStream(path, FileMode.Open, FileAccess.Read, FileShare.Read))
            using (var sha = SHA256.Create())
            {
                return Hex(sha.ComputeHash(stream));
            }
        }

        // --------------------------------------------------------------
        // Structure
        // --------------------------------------------------------------

        public sealed class StructureResult
        {
            public string Digest;

            /// <summary>The canonical text, one entry per line, in hashed order. Use for diffs.</summary>
            public List<string> Lines;

            public int Grids;
            public int Blocks;
            public int Items;
            public int Links;
            public int ExternalLinks;

            /// <summary>Non-fatal oddities: duplicate entity ids, links whose target resolves ambiguously.</summary>
            public List<string> Warnings;

            public double ElapsedMs;
        }

        private sealed class Located
        {
            public int Grid;
            public BlockShape Block;
        }

        private sealed class GridWork
        {
            public int Input;
            public GridShape Grid;
            public string LocalDigest;
            public string InboundKey;
            public int Canonical;
        }

        public static StructureResult Structure(GridGroupShape group)
        {
            if (group == null) throw new ArgumentNullException("group");
            Stopwatch watch = Stopwatch.StartNew();
            var result = new StructureResult { Lines = new List<string>(), Warnings = new List<string>() };

            // 1. Where every entity lives, so links become grid + cell.
            var where = new Dictionary<long, Located>();
            for (int g = 0; g < group.Grids.Count; g++)
            {
                GridShape grid = group.Grids[g];
                if (grid == null) throw new ArgumentException("group contains a null grid");
                foreach (BlockShape block in grid.Blocks)
                {
                    if (block == null || block.EntityId == 0) continue;
                    if (where.ContainsKey(block.EntityId))
                    {
                        result.Warnings.Add("duplicate-entity-id " + block.EntityId.ToString(CultureInfo.InvariantCulture));
                        continue;
                    }

                    where[block.EntityId] = new Located { Grid = g, Block = block };
                }
            }

            // 2. A per-grid digest that does not depend on member order: links to
            //    other members name the target cell but not the target member.
            var work = new List<GridWork>(group.Grids.Count);
            for (int g = 0; g < group.Grids.Count; g++)
            {
                List<string> local = GridLines(group.Grids[g], g, where, null, null);
                local.Sort(StringComparer.Ordinal);
                work.Add(new GridWork
                {
                    Input = g,
                    Grid = group.Grids[g],
                    LocalDigest = Sha256Hex(Utf8(string.Join("\n", local.ToArray()))),
                });
            }

            // 3. Break ties between identical members by who links to them.
            for (int g = 0; g < work.Count; g++)
            {
                var inbound = new List<string>();
                for (int s = 0; s < work.Count; s++)
                {
                    if (s == g) continue;
                    foreach (BlockShape block in work[s].Grid.Blocks)
                    {
                        if (block == null) continue;
                        foreach (BlockReference link in block.References)
                        {
                            Located target;
                            if (link == null || !where.TryGetValue(link.TargetEntityId, out target) || target.Grid != g) continue;
                            inbound.Add(work[s].LocalDigest + "|" + Escape(link.Role) + "|" + Cell(block));
                        }
                    }
                }

                inbound.Sort(StringComparer.Ordinal);
                work[g].InboundKey = string.Join(";", inbound.ToArray());
            }

            var ordered = new List<GridWork>(work);
            ordered.Sort(delegate (GridWork a, GridWork b)
            {
                int c = string.CompareOrdinal(a.LocalDigest, b.LocalDigest);
                if (c != 0) return c;
                c = string.CompareOrdinal(a.InboundKey, b.InboundKey);
                return c != 0 ? c : a.Input.CompareTo(b.Input);
            });

            var canonicalOf = new int[work.Count];
            for (int i = 0; i < ordered.Count; i++)
            {
                ordered[i].Canonical = i;
                canonicalOf[ordered[i].Input] = i;
                if (i > 0 && ordered[i].LocalDigest == ordered[i - 1].LocalDigest && ordered[i].InboundKey == ordered[i - 1].InboundKey)
                {
                    result.Warnings.Add("indistinguishable-members " + (i - 1).ToString(CultureInfo.InvariantCulture) + "," + i.ToString(CultureInfo.InvariantCulture));
                }
            }

            // 4. Canonical text: members in canonical order, lines sorted within each.
            result.Lines.Add(StructureScheme);
            result.Lines.Add("grids=" + ordered.Count.ToString(CultureInfo.InvariantCulture));
            foreach (GridWork item in ordered)
            {
                GridShape grid = item.Grid;
                var counts = new int[3];
                List<string> lines = GridLines(grid, item.Input, where, canonicalOf, counts);
                lines.Sort(StringComparer.Ordinal);

                int blockCount = 0;
                foreach (BlockShape block in grid.Blocks) if (block != null) blockCount++;

                string prefix = "g" + item.Canonical.ToString(CultureInfo.InvariantCulture);
                result.Lines.Add(prefix + "|size=" + Escape(grid.GridSize ?? "?") + "|static=" + (grid.IsStatic ? "1" : "0") +
                                 "|blocks=" + blockCount.ToString(CultureInfo.InvariantCulture));
                foreach (string line in lines) result.Lines.Add(prefix + "|" + line);

                result.Blocks += blockCount;
                result.Items += counts[0];
                result.Links += counts[1];
                result.ExternalLinks += counts[2];
            }

            result.Grids = ordered.Count;
            result.Digest = Sha256Hex(Utf8(string.Join("\n", result.Lines.ToArray())));
            result.ElapsedMs = watch.Elapsed.TotalMilliseconds;
            return result;
        }

        /// <summary>
        /// One grid's lines. With <paramref name="canonicalOf"/> null, cross-member
        /// links name only the target cell (the order-independent local pass).
        /// counts: [items, links, external links].
        /// </summary>
        private static List<string> GridLines(GridShape grid, int gridIndex, Dictionary<long, Located> where, int[] canonicalOf, int[] counts)
        {
            var lines = new List<string>(grid.Blocks.Count);
            var volatileTypes = new HashSet<string>(VolatileInventoryTypes, StringComparer.Ordinal);
            foreach (BlockShape block in grid.Blocks)
            {
                if (block == null) continue;
                string cell = Cell(block);
                string type = NormalizeType(block.TypeId);

                lines.Add("b|" + cell + "|" + Escape(type) + "/" + Escape(block.SubtypeId ?? string.Empty) +
                          "|" + Int(block.Forward) + "," + Int(block.Up) +
                          "|" + Quant(block.ColorH, 4) + "," + Quant(block.ColorS, 4) + "," + Quant(block.ColorV, 4) +
                          "|" + Escape(block.Skin ?? string.Empty) +
                          "|" + Escape(block.Owner ?? "nobody") +
                          "|" + Escape(block.ShareMode ?? "None") +
                          "|" + Quant(block.IntegrityRatio, 3) + "," + Quant(block.BuildRatio, 3));

                foreach (BlockReference link in block.References)
                {
                    if (link == null) continue;
                    Located target;
                    string at;
                    if (!where.TryGetValue(link.TargetEntityId, out target))
                    {
                        at = "external";
                        if (counts != null) counts[2]++;
                    }
                    else if (canonicalOf == null)
                    {
                        at = (target.Grid == gridIndex ? "self@" : "member@") + Cell(target.Block);
                    }
                    else
                    {
                        at = "g" + canonicalOf[target.Grid].ToString(CultureInfo.InvariantCulture) + "@" + Cell(target.Block);
                    }

                    if (counts != null) counts[1]++;
                    lines.Add("r|" + cell + "|" + Escape(link.Role ?? "?") + "|" + at);
                }

                if (volatileTypes.Contains(type)) continue;
                foreach (InventoryShape inventory in block.Inventories)
                {
                    if (inventory == null) continue;
                    var totals = new Dictionary<string, long>(StringComparer.Ordinal);
                    foreach (ItemShape item in inventory.Items)
                    {
                        if (item == null) continue;
                        string key = Escape(NormalizeType(item.TypeId)) + "/" + Escape(item.SubtypeId ?? string.Empty);
                        long sum;
                        totals.TryGetValue(key, out sum);
                        totals[key] = sum + item.RawAmount;
                    }

                    foreach (KeyValuePair<string, long> total in totals)
                    {
                        if (total.Value == 0) continue;
                        if (counts != null) counts[0]++;
                        lines.Add("i|" + cell + "|" + Int(inventory.Index) + "|" + total.Key + "|" +
                                  total.Value.ToString(CultureInfo.InvariantCulture));
                    }
                }
            }

            return lines;
        }

        /// <summary>
        /// Lines present in one canonical text and not the other, "-" for expected
        /// only and "+" for actual only, at most <paramref name="max"/> entries.
        /// </summary>
        public static List<string> Differences(IList<string> expected, IList<string> actual, int max)
        {
            var result = new List<string>();
            var left = new Dictionary<string, int>(StringComparer.Ordinal);
            foreach (string line in expected) { int n; left.TryGetValue(line, out n); left[line] = n + 1; }
            var right = new Dictionary<string, int>(StringComparer.Ordinal);
            foreach (string line in actual) { int n; right.TryGetValue(line, out n); right[line] = n + 1; }

            foreach (string line in expected)
            {
                int n;
                if (right.TryGetValue(line, out n) && n > 0) { right[line] = n - 1; continue; }
                if (result.Count >= max) return result;
                result.Add("- " + line);
            }

            foreach (string line in actual)
            {
                int n;
                if (left.TryGetValue(line, out n) && n > 0) { left[line] = n - 1; continue; }
                if (result.Count >= max) return result;
                result.Add("+ " + line);
            }

            return result;
        }

        // --------------------------------------------------------------
        // Formatting helpers. Changing any of these changes every digest:
        // bump Version.
        // --------------------------------------------------------------

        /// <summary>"MyObjectBuilder_CubeBlock" and "CubeBlock" are the same type.</summary>
        public static string NormalizeType(string typeId)
        {
            if (string.IsNullOrEmpty(typeId)) return "?";
            const string prefix = "MyObjectBuilder_";
            return typeId.StartsWith(prefix, StringComparison.Ordinal) ? typeId.Substring(prefix.Length) : typeId;
        }

        private static string Cell(BlockShape block)
        {
            return Int(block.MinX) + "," + Int(block.MinY) + "," + Int(block.MinZ);
        }

        private static string Int(int value)
        {
            return value.ToString(CultureInfo.InvariantCulture);
        }

        private static string Quant(float value, int decimals)
        {
            if (float.IsNaN(value) || float.IsInfinity(value)) return "nan";
            double rounded = Math.Round((double)value, decimals, MidpointRounding.AwayFromZero);
            if (rounded == 0) return "0";
            return rounded.ToString(decimals == 4 ? "0.####" : "0.###", CultureInfo.InvariantCulture);
        }

        private static string Escape(string value)
        {
            if (value.IndexOf('\\') < 0 && value.IndexOf('|') < 0 && value.IndexOf('\n') < 0 && value.IndexOf('\r') < 0) return value;
            return value.Replace("\\", "\\\\").Replace("|", "\\p").Replace("\n", "\\n").Replace("\r", "\\r");
        }

        private static byte[] Utf8(string text)
        {
            return new UTF8Encoding(false).GetBytes(text);
        }

        internal static string Sha256Hex(byte[] content)
        {
            using (SHA256 sha = SHA256.Create())
            {
                return Hex(sha.ComputeHash(content));
            }
        }

        private static string Hex(byte[] digest)
        {
            var hex = new StringBuilder(digest.Length * 2);
            foreach (byte value in digest) hex.Append(value.ToString("x2", CultureInfo.InvariantCulture));
            return hex.ToString();
        }
    }
}
