using System;
using System.Collections.Generic;
using System.IO;
using System.Text;
using System.Web.Script.Serialization;
using Heimdall.Native.Backup;

// Offline proof for slice J (L2-11): which voxel cells the terrain reset may send
// back to the generator. Compiles the Backup plugin's real TerrainPlanner.cs and
// Vault.cs (C# 5, no engine) and decides cells against a simulated world: grids
// with beacons, a station, characters. The engine side (finding modified cells,
// calling Keen's revert) is proven live by Test-BackupLive.ps1 -Scenario terrain.
internal static class TerrainPlannerTests
{
    private static readonly List<string> Lines = new List<string>();
    private static int _failed;

    private static void Check(string name, bool ok, string detail)
    {
        Lines.Add((ok ? "ok   " : "FAIL ") + name + (detail == null ? "" : " - " + detail));
        if (!ok) _failed++;
    }

    private static TerrainPlanner.Cell Cell(double x, double y, double z, double age)
    {
        return new TerrainPlanner.Cell
        {
            VoxelId = 77, VoxelName = "lab", VoxelKind = "asteroid", X = (int)x, Y = (int)y, Z = (int)z, Size = 64, AgeMinutes = age,
            World = new TerrainPlanner.Box(x, y, z, x + 64, y + 64, z + 64),
        };
    }

    private static TerrainPlanner.Grid Grid(long id, double x, double size, bool isStatic, int blocks, bool owned)
    {
        return new TerrainPlanner.Grid
        {
            EntityId = id, Name = "g" + id, IsStatic = isStatic, Blocks = blocks, Owned = owned,
            Bounds = new TerrainPlanner.Box(x, 0, 0, x + size, size, size),
        };
    }

    private static string Why(TerrainPlanner.Decision d)
    {
        return d.Action + " [" + string.Join(",", d.Reasons.ToArray()) + "]";
    }

    private static int Main(string[] args)
    {
        var s = new TerrainPlanner.Settings { AgeMinutes = 60, GridDistanceM = 50, PlayerDistanceM = 500, RadiusMode = "broadcast", MinBeaconRadiusM = 50, StationRadiusM = 300, MinStationBlocks = 50 };
        var none = new List<TerrainPlanner.Zone>();
        var noGrids = new List<TerrainPlanner.Grid>();
        var nobody = new List<double[]>();

        // ---- the plain cases ---------------------------------------------------------
        TerrainPlanner.Decision free = TerrainPlanner.Decide(Cell(10000, 0, 0, 120), s, none, noGrids, nobody);
        Check("old-cell-far-from-everything-is-reset", free.Action == "reset" && free.Reasons.Count == 0, Why(free));
        TerrainPlanner.Decision young = TerrainPlanner.Decide(Cell(10000, 0, 0, 59), s, none, noGrids, nobody);
        Check("a-cell-changed-recently-is-kept", young.Action == "protected" && young.Reasons.Contains("too-recent"), Why(young));
        TerrainPlanner.Decision undated = TerrainPlanner.Decide(Cell(10000, 0, 0, -1), s, none, noGrids, nobody);
        Check("a-cell-keen-cannot-date-is-kept", undated.Reasons.Contains("age-unknown"), Why(undated));
        var zero = new TerrainPlanner.Settings { AgeMinutes = 0 };
        Check("age-zero-resets-even-a-fresh-change", TerrainPlanner.Decide(Cell(10000, 0, 0, 0), zero, none, noGrids, nobody).Action == "reset", null);

        // L2-11 run terrain07: apply decided before it had read the world. Unknown protections keep the cell.
        TerrainPlanner.Decision unknown = TerrainPlanner.Decide(Cell(10000, 0, 0, 120), s, null, null, null);
        Check("unknown-protections-keep-the-cell", unknown.Action == "protected" && unknown.Reasons.Contains("protections-unknown"), Why(unknown));

        // ---- grids: under, next to, near --------------------------------------------
        var grid = Grid(5, 0, 40, false, 10, false);
        var grids = new List<TerrainPlanner.Grid> { grid };
        TerrainPlanner.Decision under = TerrainPlanner.Decide(Cell(0, 0, 0, 120), s, none, grids, nobody);
        Check("a-cell-under-a-grid-is-kept", under.Reasons.Contains("near-grid"), Why(under));
        TerrainPlanner.Decision touching = TerrainPlanner.Decide(Cell(40, 0, 0, 120), s, none, grids, nobody);
        Check("a-cell-touching-a-grid-is-kept", touching.Reasons.Contains("near-grid"), Why(touching));
        TerrainPlanner.Decision near = TerrainPlanner.Decide(Cell(40 + 49, 0, 0, 120), s, none, grids, nobody);
        Check("a-cell-49-m-from-a-grid-is-kept", near.Reasons.Contains("near-grid"), Why(near));
        TerrainPlanner.Decision past = TerrainPlanner.Decide(Cell(40 + 51, 0, 0, 120), s, none, grids, nobody);
        Check("a-cell-51-m-from-a-grid-is-reset", past.Action == "reset", Why(past));
        // The floor: an operator setting of 0 m still keeps 10 m (never under or next to a grid).
        TerrainPlanner.Settings loose = TerrainPlanner.Settings.From(new Dictionary<string, object> { { "gridDistanceM", 0 }, { "playerDistanceM", 0 }, { "ageMinutes", 0 } });
        Check("grid-and-player-floors-hold", loose.GridDistanceM == TerrainPlanner.MinGridDistanceM && loose.PlayerDistanceM == TerrainPlanner.MinPlayerDistanceM, loose.GridDistanceM + " / " + loose.PlayerDistanceM);
        TerrainPlanner.Decision floor = TerrainPlanner.Decide(Cell(40 + 9, 0, 0, 120), loose, none, grids, nobody);
        Check("a-cell-9-m-from-a-grid-is-kept-even-at-0-m", floor.Reasons.Contains("near-grid"), Why(floor));
        var broken = Grid(6, double.NaN, 40, false, 1, false);
        Check("a-grid-with-no-valid-bounds-keeps-everything", TerrainPlanner.Decide(Cell(90000, 0, 0, 120), s, none, new List<TerrainPlanner.Grid> { broken }, nobody).Reasons.Contains("near-grid"), null);

        // ---- players ------------------------------------------------------------------
        var someone = new List<double[]> { new double[] { 10000 + 32, 400, 32 } };
        TerrainPlanner.Decision player = TerrainPlanner.Decide(Cell(10000, 0, 0, 120), s, none, noGrids, someone);
        Check("a-cell-within-500-m-of-a-player-is-kept", player.Reasons.Contains("near-player"), Why(player));
        var far = new List<double[]> { new double[] { 10000 + 32, 600, 32 } };
        var close = new TerrainPlanner.Settings { AgeMinutes = 60, PlayerDistanceM = 50 };
        Check("a-cell-past-the-player-distance-is-reset", TerrainPlanner.Decide(Cell(10000, 0, 0, 120), close, none, noGrids, far).Action == "reset", null);

        // ---- beacons ---------------------------------------------------------------------
        var base1 = Grid(100, 0, 40, true, 20, true);
        base1.Beacons.Add(new TerrainPlanner.Beacon { EntityId = 101, Owner = 9, X = 20, Y = 20, Z = 20, BroadcastRadiusM = 2000 });
        var wreck = Grid(200, 50000, 40, false, 5, false);
        wreck.Beacons.Add(new TerrainPlanner.Beacon { EntityId = 201, Owner = 0, X = 50020, Y = 20, Z = 20, BroadcastRadiusM = 5000 });
        var withBeacons = new List<TerrainPlanner.Grid> { base1, wreck };
        List<TerrainPlanner.Zone> zones = TerrainPlanner.Zones(withBeacons, s);
        Check("only-owned-beacons-make-zones", zones.Count == 1 && zones[0].EntityId == 101 && zones[0].RadiusM == 2000, zones.Count + " zones");
        TerrainPlanner.Decision inBeacon = TerrainPlanner.Decide(Cell(1500, 0, 0, 120), s, zones, withBeacons, nobody);
        Check("broadcast-radius-keeps-a-cell-1500-m-away", inBeacon.Reasons.Contains("beacon-zone") && !inBeacon.Reasons.Contains("near-grid"), Why(inBeacon));
        TerrainPlanner.Decision outBeacon = TerrainPlanner.Decide(Cell(2100, 0, 0, 120), s, zones, withBeacons, nobody);
        Check("past-the-broadcast-radius-is-reset", outBeacon.Action == "reset", Why(outBeacon));
        var fixedMode = new TerrainPlanner.Settings { AgeMinutes = 60, RadiusMode = "fixed", FixedRadiusM = 1000, ProtectStations = false };
        List<TerrainPlanner.Zone> fixedZones = TerrainPlanner.Zones(withBeacons, fixedMode);
        Check("fixed-radius-replaces-the-broadcast-radius", fixedZones.Count == 1 && fixedZones[0].RadiusM == 1000
            && TerrainPlanner.Decide(Cell(1500, 0, 0, 120), fixedMode, fixedZones, withBeacons, nobody).Action == "reset"
            && TerrainPlanner.Decide(Cell(900, 0, 0, 120), fixedMode, fixedZones, withBeacons, nobody).Reasons.Contains("beacon-zone"), null);
        var tiny = Grid(300, 90000, 10, false, 3, true);
        tiny.Beacons.Add(new TerrainPlanner.Beacon { EntityId = 301, Owner = 9, X = 90005, Y = 5, Z = 5, BroadcastRadiusM = 1 });
        Check("a-beacon-turned-down-to-1-m-still-protects-the-minimum", TerrainPlanner.Zones(new List<TerrainPlanner.Grid> { tiny }, s)[0].RadiusM == 50, null);
        var off = new TerrainPlanner.Settings { AgeMinutes = 60, ProtectBeacons = false, ProtectStations = false };
        Check("beacon-protection-can-be-turned-off", TerrainPlanner.Zones(withBeacons, off).Count == 0, null);

        // ---- stations ---------------------------------------------------------------------
        var station = Grid(400, 20000, 100, true, 500, true);
        var smallBase = Grid(401, 30000, 20, true, 10, true);
        var unowned = Grid(402, 40000, 100, true, 900, false);
        var ship = Grid(403, 60000, 100, false, 900, true);
        var stationOnly = new TerrainPlanner.Settings { AgeMinutes = 60, ProtectBeacons = false, StationRadiusM = 300, MinStationBlocks = 50 };
        List<TerrainPlanner.Zone> stations = TerrainPlanner.Zones(new List<TerrainPlanner.Grid> { station, smallBase, unowned, ship }, stationOnly);
        Check("only-owned-static-grids-above-the-block-minimum-are-stations", stations.Count == 1 && stations[0].EntityId == 400, stations.Count + " zones");
        double reach = 300 + station.Bounds.HalfDiagonal;
        Check("station-zone-covers-the-station-plus-its-radius", Math.Abs(stations[0].RadiusM - reach) < 1e-9, stations[0].RadiusM.ToString());
        var stationGrids = new List<TerrainPlanner.Grid> { station };
        TerrainPlanner.Decision inStation = TerrainPlanner.Decide(Cell(20000 + 100 + 200, 0, 0, 120), stationOnly, stations, stationGrids, nobody);
        Check("a-cell-200-m-past-a-station-is-kept", inStation.Reasons.Contains("station-zone"), Why(inStation));
        TerrainPlanner.Decision outStation = TerrainPlanner.Decide(Cell(20000 + 100 + 600, 0, 0, 120), stationOnly, stations, stationGrids, nobody);
        Check("a-cell-600-m-past-a-station-is-reset", outStation.Action == "reset", Why(outStation));

        // ---- the preview ------------------------------------------------------------------
        var cells = new List<TerrainPlanner.Cell> { Cell(10000, 0, 0, 120), Cell(10064, 0, 0, 300), Cell(0, 0, 0, 120), Cell(10000, 64, 0, 10) };
        var cap = new TerrainPlanner.Settings { AgeMinutes = 60, MaxCells = 1 };
        Dictionary<string, object> preview = TerrainPlanner.Preview(cells, cap, none, grids, nobody, 1);
        var counts = (Dictionary<string, object>)preview["counts"];
        var listed = (List<object>)preview["cells"];
        Check("preview-counts", (long)counts["candidates"] == 4 && (long)counts["reset"] == 1 && (long)counts["overCap"] == 1 && (long)counts["protected"] == 2, new JavaScriptSerializer().Serialize(counts));
        Check("preview-lists-the-oldest-cell-first-within-the-cap", listed.Count == 1 && (string)((Dictionary<string, object>)listed[0])["id"] == "v77-10064-0-0-s64", null);
        Check("preview-volume-is-cell-volume", (double)counts["resetVolumeM3"] == 64.0 * 64 * 64, null);
        var reasons = (Dictionary<string, object>)preview["protectedByReason"];
        Check("preview-counts-protections-by-reason", (long)reasons["near-grid"] == 1 && (long)reasons["too-recent"] == 1, new JavaScriptSerializer().Serialize(reasons));
        Check("preview-samples-protected-cells", ((List<object>)preview["protectedSample"]).Count == 1, null);
        Check("preview-reports-the-settings-it-used", ((Dictionary<string, object>)preview["settings"])["maxCells"].Equals(1), null);
        string json = new JavaScriptSerializer().Serialize(preview);
        Check("preview-serializes", json.Contains("\"schema\":\"heimdall.terrain.preview/1\""), json.Length + " chars");
        TerrainPlanner.Cell dated = Cell(0, 0, 0, 5);
        dated.AgeSource = "before-server-start";
        Check("preview-rows-say-how-the-age-was-found", (string)TerrainPlanner.CellRow(dated, null)["ageSource"] == "before-server-start", null);

        // ---- ids and settings ---------------------------------------------------------------
        long voxel;
        int x, y, z, size;
        Check("cell-ids-round-trip", TerrainPlanner.TryParseCellId(TerrainPlanner.CellId(126263651061047623, 0, 64, 1024, 64), out voxel, out x, out y, out z, out size)
            && voxel == 126263651061047623 && x == 0 && y == 64 && z == 1024 && size == 64, null);
        bool rejects = true;
        foreach (string bad in new[] { null, "", "v7-0-0-0-s48", "v7-0-0-s64", "v0-0-0-0-s64", "v7--1-0-0-s64", "x7-0-0-0-s64", "v7-0-0-0-64", "v7-0-0-0-s64\n" })
        {
            if (TerrainPlanner.TryParseCellId(bad, out voxel, out x, out y, out z, out size)) rejects = false;
        }

        Check("bad-cell-ids-are-refused", rejects, null);
        TerrainPlanner.Settings parsed = TerrainPlanner.Settings.From((Dictionary<string, object>)new JavaScriptSerializer().DeserializeObject(
            "{\"radiusMode\":\"fixed\",\"fixedRadiusM\":750,\"cellSizeM\":48,\"maxCells\":99999,\"protectStations\":false,\"minStationBlocks\":\"x\",\"ageMinutes\":-5}"));
        Check("settings-parse-and-clamp", parsed.RadiusMode == "fixed" && parsed.FixedRadiusM == 750 && parsed.CellSizeM == 64 && parsed.MaxCells == TerrainPlanner.MaxCellsCap
            && !parsed.ProtectStations && parsed.MinStationBlocks == 50 && parsed.AgeMinutes == 0, new JavaScriptSerializer().Serialize(parsed.ToDictionary()));
        Check("an-unknown-radius-mode-falls-back-to-broadcast", TerrainPlanner.Settings.From(new Dictionary<string, object> { { "radiusMode", "huge" } }).RadiusMode == "broadcast", null);

        Lines.Add("terrain-planner checks=" + Lines.Count + " failed=" + _failed);
        foreach (string line in Lines) Console.WriteLine(line);
        if (args.Length > 0) File.WriteAllText(args[0], string.Join("\r\n", Lines.ToArray()), Encoding.UTF8);
        return _failed == 0 ? 0 : 1;
    }
}
