using System;

using System.Collections.Generic;
using System.Globalization;
using System.IO;
using System.Text;
using System.Web.Script.Serialization;
using Heimdall.Native.Shared;

/// <summary>
/// Offline proof for Heimdall.Native.Shared grid fingerprint v1. Compiles the
/// engine-free core only; no Keen process, save or grid is involved.
///
/// Claims checked:
///  - structure and identity survive engine-id remapping, world translation and
///    rotation, member reordering and block reordering;
///  - the payload digest does change under remapping (it proves bytes, not grids);
///  - every single-block change in scope is rejected by the structure digest
///    while the identity digest still says "same grid";
///  - documented exclusions really are excluded;
///  - golden digests pin the v1 canonical format.
/// </summary>
internal static class GridFingerprintTests
{
    private static int _failures;
    private static readonly List<string> Lines = new List<string>();
    private static IDictionary<string, object> _fixture;

    private static void Check(string name, bool condition, string detail)
    {
        if (!condition) _failures++;
        Lines.Add((condition ? "pass " : "fail ") + name + (string.IsNullOrEmpty(detail) ? string.Empty : " detail=" + detail));
    }

    // ------------------------------------------------------------------
    // Fixture parsing
    // ------------------------------------------------------------------

    private static IDictionary<string, object> Dict(object value) { return (IDictionary<string, object>)value; }

    private static string Str(IDictionary<string, object> data, string key, string fallback)
    {
        object value;
        return data.TryGetValue(key, out value) && value != null ? Convert.ToString(value, CultureInfo.InvariantCulture) : fallback;
    }

    private static object[] Arr(IDictionary<string, object> data, string key)
    {
        object value;
        if (!data.TryGetValue(key, out value) || value == null) return new object[0];
        var list = (object[])value;
        return list;
    }

    private static double D(object value) { return Convert.ToDouble(value, CultureInfo.InvariantCulture); }
    private static long L(object value) { return Convert.ToInt64(value, CultureInfo.InvariantCulture); }

    private static GridGroupShape Load(string name)
    {
        IDictionary<string, object> data = Dict(_fixture[name]);
        var group = new GridGroupShape { LogicalGroupId = Str(data, "logicalGroupId", null) };
        foreach (object g in Arr(data, "grids"))
        {
            IDictionary<string, object> gd = Dict(g);
            object[] pos = Arr(gd, "pos"), fwd = Arr(gd, "fwd"), up = Arr(gd, "up");
            var grid = new GridShape
            {
                LogicalGridId = Str(gd, "logicalId", null),
                EntityId = L(gd["id"]),
                GridSize = Str(gd, "size", "?"),
                IsStatic = (bool)gd["static"],
                DisplayName = Str(gd, "name", null),
                WorldX = D(pos[0]), WorldY = D(pos[1]), WorldZ = D(pos[2]),
                ForwardX = (float)D(fwd[0]), ForwardY = (float)D(fwd[1]), ForwardZ = (float)D(fwd[2]),
                UpX = (float)D(up[0]), UpY = (float)D(up[1]), UpZ = (float)D(up[2]),
            };

            foreach (object b in Arr(gd, "blocks"))
            {
                IDictionary<string, object> bd = Dict(b);
                object[] min = Arr(bd, "min"), o = Arr(bd, "o"), hsv = Arr(bd, "hsv"), integrity = Arr(bd, "int");
                var block = new BlockShape
                {
                    EntityId = L(bd["id"]),
                    TypeId = Str(bd, "type", "?"),
                    SubtypeId = Str(bd, "sub", string.Empty),
                    MinX = (int)L(min[0]), MinY = (int)L(min[1]), MinZ = (int)L(min[2]),
                    Forward = (int)L(o[0]), Up = (int)L(o[1]),
                    ColorH = hsv.Length == 3 ? (float)D(hsv[0]) : 0f,
                    ColorS = hsv.Length == 3 ? (float)D(hsv[1]) : -1f,
                    ColorV = hsv.Length == 3 ? (float)D(hsv[2]) : 0f,
                    Skin = Str(bd, "skin", string.Empty),
                    Owner = Str(bd, "owner", "nobody"),
                    ShareMode = Str(bd, "share", "None"),
                    IntegrityRatio = (float)D(integrity[0]),
                    BuildRatio = (float)D(integrity[1]),
                };

                foreach (object r in Arr(bd, "refs"))
                {
                    var pair = (object[])r;
                    block.References.Add(new BlockReference((string)pair[0], L(pair[1])));
                }

                foreach (object i in Arr(bd, "inv"))
                {
                    var pair = (object[])i;
                    var inventory = new InventoryShape { Index = (int)L(pair[0]) };
                    foreach (object item in (object[])pair[1])
                    {
                        var triple = (object[])item;
                        inventory.Items.Add(new ItemShape((string)triple[0], (string)triple[1], L(triple[2])));
                    }

                    block.Inventories.Add(inventory);
                }

                grid.Blocks.Add(block);
            }

            group.Grids.Add(grid);
        }

        return group;
    }

    // ------------------------------------------------------------------
    // Legitimate transformations
    // ------------------------------------------------------------------

    /// <summary>
    /// What a paste/restore does: every entity id replaced, links rewritten to
    /// the new ids, the group moved and rotated in the world. The external link
    /// target is remapped too (the docked partner got a new id in its own world).
    /// Members and blocks come back in a different order.
    /// </summary>
    private static void RemapAndMove(GridGroupShape group, int seed)
    {
        var random = new Random(seed);
        var map = new Dictionary<long, long>();
        Func<long, long> next = delegate (long old)
        {
            if (old == 0) return 0;
            long mapped;
            if (!map.TryGetValue(old, out mapped))
            {
                mapped = 72057594037927936L + ((long)random.Next() << 20) + random.Next(1 << 20);
                map[old] = mapped;
            }

            return mapped;
        };

        foreach (GridShape grid in group.Grids)
        {
            grid.EntityId = next(grid.EntityId);
            foreach (BlockShape block in grid.Blocks) block.EntityId = next(block.EntityId);
        }

        foreach (GridShape grid in group.Grids)
        {
            foreach (BlockShape block in grid.Blocks)
            {
                foreach (BlockReference link in block.References) link.TargetEntityId = next(link.TargetEntityId);
            }

            // Translate far away and yaw 90 degrees: forward -Z becomes +X.
            grid.WorldX += 1000000.5; grid.WorldY -= 250000.25; grid.WorldZ += 33333.125;
            float fx = grid.ForwardX, fz = grid.ForwardZ;
            grid.ForwardX = -fz; grid.ForwardZ = fx;
            Shuffle(grid.Blocks, random);
        }

        group.Grids.Reverse();
    }

    private static void Shuffle<T>(List<T> list, Random random)
    {
        for (int i = list.Count - 1; i > 0; i--)
        {
            int j = random.Next(i + 1);
            T swap = list[i]; list[i] = list[j]; list[j] = swap;
        }
    }

    /// <summary>Stand-in for an archived payload: the full shape, entity ids and positions included.</summary>
    private static byte[] PayloadOf(GridGroupShape group)
    {
        var text = new StringBuilder();
        foreach (GridShape grid in group.Grids)
        {
            text.AppendFormat(CultureInfo.InvariantCulture, "grid {0} {1} {2} {3} {4} {5}\n", grid.EntityId, grid.DisplayName, grid.WorldX, grid.WorldY, grid.WorldZ, grid.ForwardX);
            foreach (BlockShape block in grid.Blocks)
            {
                text.AppendFormat(CultureInfo.InvariantCulture, "block {0} {1}/{2} {3},{4},{5}\n", block.EntityId, block.TypeId, block.SubtypeId, block.MinX, block.MinY, block.MinZ);
                foreach (BlockReference link in block.References) text.AppendFormat(CultureInfo.InvariantCulture, "ref {0} {1}\n", link.Role, link.TargetEntityId);
            }
        }

        return new UTF8Encoding(false).GetBytes(text.ToString());
    }

    // ------------------------------------------------------------------
    // Helpers for mutations
    // ------------------------------------------------------------------

    private static BlockShape At(GridGroupShape group, string logicalGrid, int x, int y, int z)
    {
        foreach (GridShape grid in group.Grids)
        {
            if (grid.LogicalGridId != logicalGrid) continue;
            foreach (BlockShape block in grid.Blocks)
            {
                if (block.MinX == x && block.MinY == y && block.MinZ == z) return block;
            }
        }

        throw new InvalidOperationException("no block at " + logicalGrid + " " + x + "," + y + "," + z);
    }

    private static GridShape Grid(GridGroupShape group, string logicalGrid)
    {
        foreach (GridShape grid in group.Grids) if (grid.LogicalGridId == logicalGrid) return grid;
        throw new InvalidOperationException("no grid " + logicalGrid);
    }

    private sealed class Mutation
    {
        public string Name;
        public Action<GridGroupShape> Apply;
        public Mutation(string name, Action<GridGroupShape> apply) { Name = name; Apply = apply; }
    }

    // ------------------------------------------------------------------

    private static int Main(string[] args)
    {
        if (args.Length < 2)
        {
            Console.Error.WriteLine("usage: HeimdallGridFingerprintTests <fixture.json> <summary.json>");
            return 2;
        }

        _fixture = Dict(new JavaScriptSerializer { MaxJsonLength = int.MaxValue }.DeserializeObject(File.ReadAllText(args[0])));
        IDictionary<string, object> expected = Dict(_fixture["expected"]);
        Check("fixture-version", Str(expected, "fingerprintVersion", "") == GridFingerprint.Version.ToString(CultureInfo.InvariantCulture), Str(expected, "fingerprintVersion", ""));

        // ---- baseline -------------------------------------------------
        GridGroupShape original = Load("ship");
        GridFingerprint.StructureResult baseStructure = GridFingerprint.Structure(original);
        string baseIdentity = GridFingerprint.Identity(original);
        string basePayload = GridFingerprint.Payload(PayloadOf(original));

        Check("baseline-counts", baseStructure.Grids == 2 && baseStructure.Blocks == 12 && baseStructure.Links == 3 && baseStructure.ExternalLinks == 1,
            "grids=" + baseStructure.Grids + " blocks=" + baseStructure.Blocks + " links=" + baseStructure.Links + " external=" + baseStructure.ExternalLinks + " items=" + baseStructure.Items);
        // Cargo: Iron (two stacks summed) and SteelPlate. The reactor's uranium is volatile.
        Check("baseline-items-volatile-excluded", baseStructure.Items == 2, "items=" + baseStructure.Items);
        Check("baseline-no-warnings", baseStructure.Warnings.Count == 0, string.Join(";", baseStructure.Warnings.ToArray()));
        Check("baseline-iron-summed", baseStructure.Lines.Exists(delegate (string l) { return l.EndsWith("|0|Ore/Iron|5000000000", StringComparison.Ordinal); }), null);
        Check("golden-ship-structure", Str(expected, "shipStructure", "") == baseStructure.Digest, baseStructure.Digest);
        Check("golden-ship-identity", Str(expected, "shipIdentity", "") == baseIdentity, baseIdentity);
        Check("deterministic", GridFingerprint.Structure(Load("ship")).Digest == baseStructure.Digest, null);

        // ---- legitimate remap + world move ----------------------------
        for (int seed = 1; seed <= 5; seed++)
        {
            GridGroupShape moved = Load("ship");
            RemapAndMove(moved, seed);
            GridFingerprint.StructureResult s = GridFingerprint.Structure(moved);
            List<string> diff = GridFingerprint.Differences(baseStructure.Lines, s.Lines, 4);
            Check("remap-structure-matches seed=" + seed, s.Digest == baseStructure.Digest, string.Join(" ; ", diff.ToArray()));
            Check("remap-identity-matches seed=" + seed, GridFingerprint.Identity(moved) == baseIdentity, null);
            Check("remap-payload-differs seed=" + seed, GridFingerprint.Payload(PayloadOf(moved)) != basePayload, null);
            Check("remap-links-still-resolve seed=" + seed, s.Links == 3 && s.ExternalLinks == 1, "links=" + s.Links + " external=" + s.ExternalLinks);
        }

        // ---- excluded changes must not move the structure digest ------
        var excluded = new List<Mutation>
        {
            new Mutation("rename-grid", delegate (GridGroupShape g) { Grid(g, "grid-ship-01").DisplayName = "Renamed"; }),
            new Mutation("reactor-fuel-burned", delegate (GridGroupShape g) { At(g, "grid-ship-01", 2, 1, 0).Inventories[0].Items[0].RawAmount = 900000; }),
            new Mutation("cargo-restacked", delegate (GridGroupShape g)
            {
                List<ItemShape> items = At(g, "grid-ship-01", 1, 1, 0).Inventories[0].Items;
                items.RemoveAt(2);
                items[0].RawAmount = 5000000000;
            }),
            new Mutation("subgrid-pose-drift", delegate (GridGroupShape g) { Grid(g, "grid-ship-02").WorldY += 0.75; }),
            new Mutation("color-below-precision", delegate (GridGroupShape g) { At(g, "grid-ship-01", 0, 0, 0).ColorV += 0.00001f; }),
        };

        foreach (Mutation m in excluded)
        {
            GridGroupShape copy = Load("ship");
            m.Apply(copy);
            GridFingerprint.StructureResult s = GridFingerprint.Structure(copy);
            Check("excluded-accepted " + m.Name, s.Digest == baseStructure.Digest, string.Join(" ; ", GridFingerprint.Differences(baseStructure.Lines, s.Lines, 4).ToArray()));
        }

        // ---- single-block changes must be rejected --------------------
        var rejected = new List<Mutation>
        {
            new Mutation("subtype", delegate (GridGroupShape g) { At(g, "grid-ship-01", 1, 0, 0).SubtypeId = "LargeHeavyBlockArmorBlock"; }),
            new Mutation("type-same-subtype", delegate (GridGroupShape g) { At(g, "grid-ship-01", 1, 1, 0).TypeId = "MyObjectBuilder_Collector"; }),
            new Mutation("moved-one-cell", delegate (GridGroupShape g) { At(g, "grid-ship-01", 1, 0, 0).MinZ = 1; }),
            new Mutation("orientation", delegate (GridGroupShape g) { At(g, "grid-ship-01", 0, 1, 0).Forward = 1; }),
            new Mutation("colour", delegate (GridGroupShape g) { At(g, "grid-ship-01", 1, 0, 0).ColorH = 0.33f; }),
            new Mutation("skin", delegate (GridGroupShape g) { At(g, "grid-ship-01", 0, 0, 0).Skin = "Clean_Armor"; }),
            new Mutation("owner", delegate (GridGroupShape g) { At(g, "grid-ship-01", 0, 1, 0).Owner = "steam:76561190000000002"; }),
            new Mutation("share-mode", delegate (GridGroupShape g) { At(g, "grid-ship-01", 1, 1, 0).ShareMode = "All"; }),
            new Mutation("damage", delegate (GridGroupShape g) { At(g, "grid-ship-01", 1, 0, 0).IntegrityRatio = 0.5f; }),
            new Mutation("construction", delegate (GridGroupShape g) { At(g, "grid-ship-01", 2, 2, 0).BuildRatio = 0.6f; }),
            new Mutation("cargo-amount", delegate (GridGroupShape g) { At(g, "grid-ship-01", 1, 1, 0).Inventories[0].Items[1].RawAmount += 1000000; }),
            new Mutation("cargo-item", delegate (GridGroupShape g) { At(g, "grid-ship-01", 1, 1, 0).Inventories[0].Items[1].SubtypeId = "InteriorPlate"; }),
            new Mutation("cargo-inventory-index", delegate (GridGroupShape g) { At(g, "grid-ship-01", 1, 1, 0).Inventories[0].Index = 1; }),
            new Mutation("block-removed", delegate (GridGroupShape g) { GridShape s = Grid(g, "grid-ship-02"); s.Blocks.Remove(At(g, "grid-ship-02", 0, 1, 0)); }),
            new Mutation("block-added", delegate (GridGroupShape g)
            {
                Grid(g, "grid-ship-02").Blocks.Add(new BlockShape { TypeId = "CubeBlock", SubtypeId = "LargeBlockArmorBlock", MinX = 0, MinY = 3, Up = 2, ColorS = -0.8f, ColorV = 0.55f, Owner = "steam:76561190000000001", ShareMode = "None", IntegrityRatio = 1, BuildRatio = 1 });
            }),
            new Mutation("rotor-detached", delegate (GridGroupShape g) { At(g, "grid-ship-01", 0, 2, 0).References.Clear(); }),
            new Mutation("connector-retargeted-inside", delegate (GridGroupShape g) { At(g, "grid-ship-01", 1, 2, 0).References[0].TargetEntityId = 144115188075855202; }),
            new Mutation("grid-static", delegate (GridGroupShape g) { Grid(g, "grid-ship-01").IsStatic = true; }),
            new Mutation("grid-size", delegate (GridGroupShape g) { Grid(g, "grid-ship-02").GridSize = "Small"; }),
        };

        GridShape baseShip = Grid(Load("ship"), "grid-ship-01");
        foreach (Mutation m in rejected)
        {
            GridGroupShape copy = Load("ship");
            m.Apply(copy);
            GridFingerprint.StructureResult s = GridFingerprint.Structure(copy);
            List<string> diff = GridFingerprint.Differences(baseStructure.Lines, s.Lines, 6);
            Check("single-change-rejected " + m.Name, s.Digest != baseStructure.Digest && diff.Count > 0, string.Join(" ; ", diff.ToArray()));
            Check("single-change-same-identity " + m.Name, GridFingerprint.Identity(copy) == baseIdentity, null);

            // The same change after a remap and move is still rejected.
            GridGroupShape remapped = Load("ship");
            m.Apply(remapped);
            RemapAndMove(remapped, 42);
            Check("single-change-rejected-after-remap " + m.Name, GridFingerprint.Structure(remapped).Digest == s.Digest, null);
        }

        // ---- the v0 recipe's blind spot ------------------------------
        GridGroupShape typeChanged = Load("ship");
        At(typeChanged, "grid-ship-01", 1, 1, 0).TypeId = "MyObjectBuilder_Collector";
        Check("legacy-v0-type-collision-documented",
            LegacyRecipes.SharedStructureV0(Grid(typeChanged, "grid-ship-01")) == LegacyRecipes.SharedStructureV0(baseShip), null);
        GridGroupShape colourChanged = Load("ship");
        At(colourChanged, "grid-ship-01", 1, 0, 0).ColorH = 0.33f;
        Check("legacy-v0-colour-blind-documented",
            LegacyRecipes.SharedStructureV0(Grid(colourChanged, "grid-ship-01")) == LegacyRecipes.SharedStructureV0(baseShip), null);
        GridGroupShape turned = Load("ship");
        At(turned, "grid-ship-01", 0, 1, 0).Forward = 1;
        Check("legacy-fence-v0-orientation-blind-documented",
            LegacyRecipes.FenceStructureV0(Grid(turned, "grid-ship-01")) == LegacyRecipes.FenceStructureV0(baseShip), null);

        // ---- identity ------------------------------------------------
        GridGroupShape unassigned = Load("ship");
        Grid(unassigned, "grid-ship-02").LogicalGridId = null;
        Check("identity-null-when-unassigned", GridFingerprint.Identity(unassigned) == null, null);
        GridGroupShape other = Load("ship");
        Grid(other, "grid-ship-02").LogicalGridId = "grid-ship-99";
        Check("identity-differs-for-other-logical-grid", GridFingerprint.Identity(other) != baseIdentity, null);
        Check("identity-structure-independent", GridFingerprint.Identity(typeChanged) == baseIdentity, null);

        // ---- payload -------------------------------------------------
        byte[] bytes = PayloadOf(original);
        Check("payload-stable", GridFingerprint.Payload(bytes) == basePayload, basePayload);
        bytes[bytes.Length / 2] ^= 1;
        Check("payload-one-bit-rejected", GridFingerprint.Payload(bytes) != basePayload, null);

        // ---- identical members (tie break) ---------------------------
        GridFingerprint.StructureResult twins = GridFingerprint.Structure(Load("twins"));
        Check("golden-twins-structure", Str(expected, "twinsStructure", "") == twins.Digest, twins.Digest);
        Check("twins-no-ambiguity-warning", twins.Warnings.Count == 0, string.Join(";", twins.Warnings.ToArray()));
        for (int seed = 7; seed <= 11; seed++)
        {
            GridGroupShape t = Load("twins");
            RemapAndMove(t, seed);
            Check("twins-remap-matches seed=" + seed, GridFingerprint.Structure(t).Digest == twins.Digest, null);
        }

        GridGroupShape twinChanged = Load("twins");
        At(twinChanged, "grid-twins-b", 0, 1, 0).ColorH = 0.5f;
        Check("twins-one-member-changed-rejected", GridFingerprint.Structure(twinChanged).Digest != twins.Digest, null);

        // ---- summary -------------------------------------------------
        var summary = new Dictionary<string, object>
        {
            { "schema", "heimdall.grid-fingerprint.tests/1" },
            { "fixtureMode", true },
            { "fingerprintVersion", GridFingerprint.Version },
            { "structureScheme", GridFingerprint.StructureScheme },
            { "identityScheme", GridFingerprint.IdentityScheme },
            { "payloadScheme", GridFingerprint.PayloadScheme },
            { "shipStructure", baseStructure.Digest },
            { "shipIdentity", baseIdentity },
            { "twinsStructure", twins.Digest },
            { "shipCanonical", baseStructure.Lines },
            { "checks", Lines.Count },
            { "failures", _failures },
            { "results", Lines },
        };
        File.WriteAllText(args[1], new JavaScriptSerializer().Serialize(summary));
        foreach (string line in Lines) Console.WriteLine(line);
        Console.WriteLine("grid-fingerprint-tests checks=" + Lines.Count + " failures=" + _failures);
        return _failures == 0 ? 0 : 1;
    }
}
