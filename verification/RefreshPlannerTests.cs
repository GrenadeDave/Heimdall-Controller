using System;
using System.Collections.Generic;
using System.IO;
using System.Text;
using Heimdall.Native.Backup;

// Offline proof for L2-12 (block refresh on spawn): the capacity rule, the swap
// compatibility rule and the settings, from the Backup plugin's real
// RefreshPlanner.cs (C# 5, no engine). The engine side (the hook on MyCubeGrid.Init,
// the definition resolver, the live sweep) is proven by Test-BackupLive.ps1
// -Scenario refresh.
internal static class RefreshPlannerTests
{
    private static readonly List<string> Lines = new List<string>();
    private static int _failed;

    private static void Check(string name, bool ok, string detail)
    {
        Lines.Add((ok ? "ok   " : "FAIL ") + name + (detail == null ? "" : " - " + detail));
        if (!ok) _failed++;
    }

    private static string Show(RefreshPlanner.InventoryDecision d)
    {
        var parts = new List<string>();
        foreach (RefreshPlanner.FieldChange c in d.Changes) parts.Add(c.Field + ":" + c.Action + ":" + c.From + "->" + c.To);
        return d.Outcome + " [" + string.Join(", ", parts.ToArray()) + "]";
    }

    private static RefreshPlanner.Capacity Def(double volume)
    {
        return new RefreshPlanner.Capacity { Volume = volume };
    }

    private static RefreshPlanner.Content Holds(double volume, double mass, long entries)
    {
        return new RefreshPlanner.Content { Volume = volume, Mass = mass, Entries = entries };
    }

    private static RefreshPlanner.BlockInfo Block(string id, string type, string grid, int x, int y, int z, string mounts)
    {
        return new RefreshPlanner.BlockInfo { Id = id, TypeId = type, CubeSize = grid, Size = new[] { x, y, z }, MountKey = mounts, Public = true };
    }

    private static int Main(string[] args)
    {
        // ---- capacity ---------------------------------------------------------------
        // The owner's case: the assembler's saved volume is the prefab's old 4 m3; the
        // definition now says 8 m3 (a mod raised it).
        RefreshPlanner.InventoryDecision raise = RefreshPlanner.DecideInventory(4.0, null, null, Def(8.0), Holds(3.5, 900, 4), 3);
        Check("a-stale-smaller-capacity-is-raised-to-the-definition", raise.Outcome == "fixed" && raise.NewVolume == 8.0 && raise.Changes[0].Action == "raise", Show(raise));

        RefreshPlanner.InventoryDecision same = RefreshPlanner.DecideInventory(8.0, null, null, Def(8.0), Holds(3.5, 900, 4), 3);
        Check("a-current-capacity-is-left-alone", same.Outcome == "unchanged" && !same.Changed, Show(same));

        RefreshPlanner.InventoryDecision unsaved = RefreshPlanner.DecideInventory(null, null, null, Def(8.0), Holds(3.5, 900, 4), 3);
        Check("no-saved-capacity-means-keen-already-uses-the-definition", unsaved.Outcome == "unchanged", Show(unsaved));

        RefreshPlanner.InventoryDecision fits = RefreshPlanner.DecideInventory(8.0, null, null, Def(4.0), Holds(3.0, 900, 4), 1);
        Check("a-bigger-saved-capacity-is-lowered-when-the-items-fit", fits.Outcome == "fixed" && fits.NewVolume == 4.0 && fits.Changes[0].Action == "lower", Show(fits));

        RefreshPlanner.InventoryDecision overfill = RefreshPlanner.DecideInventory(8.0, null, null, Def(4.0), Holds(6.0, 900, 4), 1);
        Check("never-lowered-below-the-contents-overfill-kept-and-logged", overfill.Outcome == "overfill-kept" && !overfill.Changed && overfill.Overfill, Show(overfill));

        // With the world's inventory multiplier at 3, 4 m3 holds 12 m3, so 6 m3 fits.
        RefreshPlanner.InventoryDecision multiplied = RefreshPlanner.DecideInventory(8.0, null, null, Def(4.0), Holds(6.0, 900, 4), 3);
        Check("a-multiplier-above-1-is-not-counted-on-the-operator-may-lower-it", multiplied.Outcome == "overfill-kept", Show(multiplied));
        RefreshPlanner.InventoryDecision tiny = RefreshPlanner.DecideInventory(8.0, null, null, Def(4.0), Holds(6.0, 900, 4), 0.5);
        Check("a-multiplier-below-1-shrinks-what-fits", tiny.Outcome == "overfill-kept", Show(tiny));
        RefreshPlanner.InventoryDecision tinyFits = RefreshPlanner.DecideInventory(8.0, null, null, Def(4.0), Holds(1.9, 900, 4), 0.5);
        Check("with-a-0.5-multiplier-1.9-m3-fits-a-4-m3-definition", tinyFits.Outcome == "fixed", Show(tinyFits));

        var withMass = new RefreshPlanner.Capacity { Volume = 8.0, Mass = 1000, Items = 10 };
        RefreshPlanner.InventoryDecision mixed = RefreshPlanner.DecideInventory(4.0, 5000, 50, withMass, Holds(3.0, 2000, 4), 1);
        Check("each-field-alone-volume-raised-mass-kept-items-lowered",
            mixed.Outcome == "partly-fixed" && mixed.NewVolume == 8.0 && !mixed.NewMass.HasValue && mixed.NewItems == 10, Show(mixed));

        RefreshPlanner.InventoryDecision unlimited = RefreshPlanner.DecideInventory(4.0, 9.3e12, 2147483647, Def(8.0), Holds(1, 1, 1), 1);
        Check("unlimited-mass-and-item-count-stay-unlimited", unlimited.Outcome == "fixed" && unlimited.Changes.Count == 1, Show(unlimited));

        RefreshPlanner.InventoryDecision rounding = RefreshPlanner.DecideInventory(15.625001, null, null, Def(15.625), Holds(0, 0, 0), 1);
        Check("a-one-step-fixed-point-difference-is-not-a-change", rounding.Outcome == "unchanged", Show(rounding));

        RefreshPlanner.InventoryDecision unknownItem = RefreshPlanner.DecideInventory(8.0, null, null, Def(4.0), Holds(double.MaxValue, double.MaxValue, long.MaxValue / 2), 1);
        Check("contents-with-an-unknown-item-are-never-lowered", unknownItem.Outcome == "overfill-kept", Show(unknownItem));

        RefreshPlanner.InventoryDecision again = RefreshPlanner.DecideInventory(raise.NewVolume, null, null, Def(8.0), Holds(3.5, 900, 4), 3);
        Check("idempotent-a-refreshed-inventory-needs-nothing-the-second-time", again.Outcome == "unchanged", Show(again));

        // ---- swaps ------------------------------------------------------------------
        RefreshPlanner.BlockInfo small = Block("CargoContainer/LargeBlockSmallContainer", "CargoContainer", "Large", 1, 1, 1, "6:a");
        RefreshPlanner.BlockInfo smallMod = Block("CargoContainer/ModSmallContainer", "MyObjectBuilder_CargoContainer", "Large", 1, 1, 1, "6:a");
        RefreshPlanner.BlockInfo large = Block("CargoContainer/LargeBlockLargeContainer", "CargoContainer", "Large", 3, 3, 3, "6:b");
        RefreshPlanner.BlockInfo smallGrid = Block("CargoContainer/SmallBlockSmallContainer", "CargoContainer", "Small", 1, 1, 1, "6:a");
        RefreshPlanner.BlockInfo assembler = Block("Assembler/LargeAssembler", "Assembler", "Large", 1, 1, 1, "6:a");
        RefreshPlanner.BlockInfo otherMounts = Block("CargoContainer/HalfOpen", "CargoContainer", "Large", 1, 1, 1, "3:c");
        Check("swap-same-type-size-and-mounts-is-allowed", RefreshPlanner.SwapCheck(small, smallMod) == null, RefreshPlanner.SwapCheck(small, smallMod));
        Check("swap-to-another-block-size-is-refused", RefreshPlanner.SwapCheck(small, large) == "block-size-differs", RefreshPlanner.SwapCheck(small, large));
        Check("swap-across-grid-sizes-is-refused", RefreshPlanner.SwapCheck(small, smallGrid) == "grid-size-differs", RefreshPlanner.SwapCheck(small, smallGrid));
        Check("swap-to-another-block-type-is-refused", RefreshPlanner.SwapCheck(small, assembler) == "type-differs", RefreshPlanner.SwapCheck(small, assembler));
        Check("swap-with-other-mount-points-is-refused", RefreshPlanner.SwapCheck(small, otherMounts) == "mount-points-differ", RefreshPlanner.SwapCheck(small, otherMounts));
        Check("swap-to-an-unknown-block-is-refused", RefreshPlanner.SwapCheck(small, null) == "to-unknown", null);
        Check("swap-to-itself-is-refused", RefreshPlanner.SwapCheck(small, small) == "same-block", null);

        var catalog = new Dictionary<string, RefreshPlanner.BlockInfo>();
        foreach (RefreshPlanner.BlockInfo b in new[] { small, smallMod, large, smallGrid, assembler, otherMounts }) catalog[RefreshPlanner.NormalizeId(b.Id)] = b;
        var rules = new List<RefreshPlanner.SwapRule>
        {
            new RefreshPlanner.SwapRule { From = "MyObjectBuilder_CargoContainer/LargeBlockSmallContainer", To = "CargoContainer/ModSmallContainer" },
            new RefreshPlanner.SwapRule { From = "CargoContainer/LargeBlockLargeContainer", To = "Assembler/LargeAssembler" },
            new RefreshPlanner.SwapRule { From = "CargoContainer/ModSmallContainer", To = "CargoContainer/LargeBlockSmallContainer" },
            new RefreshPlanner.SwapRule { From = "CargoContainer/LargeBlockSmallContainer", To = "CargoContainer/ModSmallContainer" },
        };
        List<RefreshPlanner.SwapRule> accepted;
        List<Dictionary<string, object>> verdicts = RefreshPlanner.CheckSwaps(rules, catalog, out accepted);
        Check("check-swaps-refuses-incompatible-chained-and-duplicate-rules",
            verdicts.Count == 4 && (string)verdicts[1]["reason"] == "type-differs" && (string)verdicts[0]["reason"] == "chained" && (string)verdicts[2]["reason"] == "chained" && accepted.Count == 0,
            string.Join("; ", verdicts.ConvertAll(v => v["from"] + "->" + v["to"] + "=" + (v["reason"] ?? "ok")).ToArray()));
        var good = new List<RefreshPlanner.SwapRule> { rules[0] };
        RefreshPlanner.CheckSwaps(good, catalog, out accepted);
        Check("a-compatible-rule-is-accepted-under-either-type-spelling", accepted.Count == 1, null);
        Check("swaps-skip-restores-transfers-and-fix-ship-by-default",
            RefreshPlanner.SwapFor(accepted, "CargoContainer/LargeBlockSmallContainer", "mes") != null &&
            RefreshPlanner.SwapFor(accepted, "CargoContainer/LargeBlockSmallContainer", "restore") == null &&
            RefreshPlanner.SwapFor(accepted, "CargoContainer/LargeBlockSmallContainer", "transfer") == null &&
            RefreshPlanner.SwapFor(accepted, "CargoContainer/LargeBlockSmallContainer", "fix-ship") == null, null);
        accepted[0].Sources = new List<string> { "restore" };
        Check("a-rule-may-name-its-sources", RefreshPlanner.SwapFor(accepted, "CargoContainer/LargeBlockSmallContainer", "restore") != null &&
            RefreshPlanner.SwapFor(accepted, "CargoContainer/LargeBlockSmallContainer", "mes") == null, null);

        string k1 = RefreshPlanner.MountKey(new List<double[]> { new double[] { 0, 0, 1, 0, 0, 0, 1, 1, 0, 0, 0, 1 }, new double[] { 1, 0, 0, 0, 0, 0, 1, 1, 0, 0, 0, 1 } });
        string k2 = RefreshPlanner.MountKey(new List<double[]> { new double[] { 1, 0, 0, 0, 0, 0, 1, 1, 0, 0, 0, 1 }, new double[] { 0, 0, 1, 0, 0, 0, 1, 1, 0, 0, 0, 1 } });
        string k3 = RefreshPlanner.MountKey(new List<double[]> { new double[] { 1, 0, 0, 0, 0, 0, 1, 0.5, 0, 0, 0, 1 }, new double[] { 0, 0, 1, 0, 0, 0, 1, 1, 0, 0, 0, 1 } });
        Check("mount-key-ignores-order-and-sees-a-smaller-face", k1 == k2 && k1 != k3, k1);

        // ---- settings ---------------------------------------------------------------
        var fresh = new RefreshPlanner.Settings();
        Check("off-by-default-and-preview-when-first-enabled", !fresh.Enabled && fresh.Mode == "preview" && !fresh.Applies, null);
        Check("world-load-is-off-by-default-every-spawn-source-is-on", !fresh.SourceOn["world-load"] && fresh.SourceOn["mes"] && fresh.SourceOn["restore"] && fresh.SourceOn["projector"], null);
        var json = new System.Web.Script.Serialization.JavaScriptSerializer();
        var raw = (Dictionary<string, object>)json.DeserializeObject(
            "{\"enabled\":true,\"mode\":\"apply\",\"revision\":7,\"sources\":{\"paste\":false,\"bogus\":true},\"swaps\":[{\"from\":\"CargoContainer/A\",\"to\":\"CargoContainer/B\",\"sources\":[\"mes\"]},{\"from\":\"nope\",\"to\":\"CargoContainer/B\"}]}");
        var refused = new List<string>();
        RefreshPlanner.Settings parsed = RefreshPlanner.Settings.From(raw, refused);
        Check("settings-parse-mode-sources-and-swaps", parsed.Enabled && parsed.Applies && parsed.Revision == 7 && !parsed.Watches("paste") && parsed.Watches("mes") && parsed.Swaps.Count == 1 && parsed.Swaps[0].Sources.Count == 1,
            string.Join(",", refused.ToArray()));
        Check("unknown-sources-and-bad-ids-are-refused-not-guessed", refused.Contains("source:bogus") && refused.Count == 2, string.Join(",", refused.ToArray()));
        var roundTrip = RefreshPlanner.Settings.From((Dictionary<string, object>)json.DeserializeObject(json.Serialize(parsed.ToDictionary())), null);
        Check("settings-round-trip", roundTrip.Enabled && roundTrip.Mode == "apply" && roundTrip.Swaps.Count == 1 && !roundTrip.SourceOn["paste"], null);
        var weird = RefreshPlanner.Settings.From((Dictionary<string, object>)json.DeserializeObject("{\"enabled\":true,\"mode\":\"yes\"}"), null);
        Check("an-unknown-mode-means-preview", weird.Mode == "preview" && !weird.Applies, null);
        // ---- L2-21: a projector's hologram is never refreshed -----------------------------
        Check("hologram-from-the-projector-clipboard", RefreshPlanner.IsHologramCreation(new[] { "Sandbox.Game.Entities.MyCubeGrid.Init", "Sandbox.Game.Entities.MyEntities.CreateFromObjectBuilder", "Sandbox.Game.Entities.Cube.MyProjectorClipboard.Activate", "Sandbox.Game.Entities.Blocks.MyProjectorBase.InitializeClipboard" }), null);
        Check("hologram-from-a-new-blueprint", RefreshPlanner.IsHologramCreation(new[] { "Sandbox.Game.Entities.Cube.MyGridClipboard.Activate", "Sandbox.Game.Entities.Blocks.MyProjectorBase.SetNewBlueprint" }), null);
        Check("a-spawned-projection-is-a-real-grid", !RefreshPlanner.IsHologramCreation(new[] { "Sandbox.Game.Entities.Cube.MyProjectorClipboard.Activate", "Sandbox.Game.Entities.Blocks.MyProjectorBase.OnConfirmSpawnProjection" }), null);
        Check("a-paste-is-not-a-hologram", !RefreshPlanner.IsHologramCreation(new[] { "Sandbox.Game.Entities.Cube.MyGridClipboard.PasteGrid", "Sandbox.Game.Entities.MyCubeBuilder.Paste" }), null);
        Check("welding-from-a-projection-is-not-a-hologram", !RefreshPlanner.IsHologramCreation(new[] { "Sandbox.Game.Entities.MyCubeGrid.BuildBlockRequestInternal", "Sandbox.Game.Entities.Blocks.MyProjectorBase.BuildInternal" }), null);
        Check("hologram-source-is-not-a-refresh-source", Array.IndexOf(RefreshPlanner.Sources, RefreshPlanner.HologramSource) < 0, null);

        string output = args.Length > 0 ? args[0] : "refresh-planner.txt";
        Lines.Add((_failed == 0 ? "PASS " : "FAIL ") + (Lines.Count - _failed) + "/" + Lines.Count);
        File.WriteAllText(output, string.Join("\n", Lines.ToArray()) + "\n", new UTF8Encoding(false));
        foreach (string line in Lines) Console.WriteLine(line);
        return _failed == 0 ? 0 : 1;
    }
}
