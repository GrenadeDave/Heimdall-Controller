using System;
using System.Collections.Generic;
using System.Globalization;

namespace Heimdall.Native.Backup
{
    /// <summary>
    /// Terrain (voxel) reset, slice J (L2-11): which modified voxel cells may go back
    /// to the generator, decided without the engine so the offline tests run the
    /// same code as the server.
    ///
    /// A cell is a cube of voxels (cellSizeM, a power of two) inside one voxel map.
    /// It is reset only if every rule lets it go:
    ///
    ///   too-recent      the cell was changed less than ageMinutes ago: Keen's own
    ///                   change time for writes since the server started, otherwise
    ///                   the server's uptime (the change was already on disk)
    ///   beacon-zone     it overlaps the sphere around an owned beacon (the beacon's
    ///                   broadcast radius, or a fixed radius the operator sets)
    ///   station-zone    it overlaps the sphere around an owned static grid of at least
    ///                   minStationBlocks blocks (stationRadiusM past the grid's bounds)
    ///   near-grid       it is within gridDistanceM of any grid's bounds (at least 10 m:
    ///                   never under or next to a grid)
    ///   near-player     it is within playerDistanceM of any character (at least 50 m)
    ///   outside-sector  (Controller) not wholly inside this node's own sector
    ///
    /// Engine-free: plain doubles, no VRage types. C# 5.
    /// </summary>
    internal static class TerrainPlanner
    {
        internal const string SettingsSchema = "heimdall.terrain.settings/1";
        internal const string PreviewSchema = "heimdall.terrain.preview/1";
        internal const string ApplySchema = "heimdall.terrain.apply/1";
        internal const double MinGridDistanceM = 10;
        internal const double MinPlayerDistanceM = 50;
        internal const int MaxCellsCap = 2000;

        internal sealed class Settings
        {
            public bool ProtectBeacons = true;
            public string RadiusMode = "broadcast";
            public double FixedRadiusM = 500;
            public double MinBeaconRadiusM = 50;
            public bool ProtectStations = true;
            public double StationRadiusM = 300;
            public int MinStationBlocks = 50;
            public double GridDistanceM = 50;
            public double PlayerDistanceM = 500;
            public double AgeMinutes = 1440;
            public int CellSizeM = 64;
            public int MaxCells = 500;

            /// <summary>Read the job's settings, clamped to the safety floors (a bad value never widens a reset).</summary>
            public static Settings From(Dictionary<string, object> d)
            {
                var s = new Settings();
                if (d == null) return s;
                s.ProtectBeacons = Flag(d, "protectBeacons", s.ProtectBeacons);
                string mode = Vault.Str(d, "radiusMode");
                s.RadiusMode = mode == "fixed" ? "fixed" : "broadcast";
                s.FixedRadiusM = Clamp(Num(d, "fixedRadiusM", s.FixedRadiusM), 0, 100000);
                s.MinBeaconRadiusM = Clamp(Num(d, "minBeaconRadiusM", s.MinBeaconRadiusM), 0, 100000);
                s.ProtectStations = Flag(d, "protectStations", s.ProtectStations);
                s.StationRadiusM = Clamp(Num(d, "stationRadiusM", s.StationRadiusM), 0, 100000);
                s.MinStationBlocks = (int)Clamp(Num(d, "minStationBlocks", s.MinStationBlocks), 1, 1000000);
                s.GridDistanceM = Clamp(Num(d, "gridDistanceM", s.GridDistanceM), MinGridDistanceM, 100000);
                s.PlayerDistanceM = Clamp(Num(d, "playerDistanceM", s.PlayerDistanceM), MinPlayerDistanceM, 100000);
                s.AgeMinutes = Clamp(Num(d, "ageMinutes", s.AgeMinutes), 0, 525600);
                int cell = (int)Num(d, "cellSizeM", s.CellSizeM);
                s.CellSizeM = (cell == 16 || cell == 32 || cell == 64 || cell == 128 || cell == 256) ? cell : 64;
                s.MaxCells = (int)Clamp(Num(d, "maxCells", s.MaxCells), 1, MaxCellsCap);
                return s;
            }

            public Dictionary<string, object> ToDictionary()
            {
                return new Dictionary<string, object>
                {
                    { "protectBeacons", ProtectBeacons }, { "radiusMode", RadiusMode }, { "fixedRadiusM", FixedRadiusM },
                    { "minBeaconRadiusM", MinBeaconRadiusM }, { "protectStations", ProtectStations }, { "stationRadiusM", StationRadiusM },
                    { "minStationBlocks", MinStationBlocks }, { "gridDistanceM", GridDistanceM }, { "playerDistanceM", PlayerDistanceM },
                    { "ageMinutes", AgeMinutes }, { "cellSizeM", CellSizeM }, { "maxCells", MaxCells },
                };
            }
        }

        /// <summary>An axis-aligned box in world metres.</summary>
        internal struct Box
        {
            public double MinX, MinY, MinZ, MaxX, MaxY, MaxZ;

            public Box(double minX, double minY, double minZ, double maxX, double maxY, double maxZ)
            {
                MinX = minX; MinY = minY; MinZ = minZ; MaxX = maxX; MaxY = maxY; MaxZ = maxZ;
            }

            public double[] Center { get { return new[] { (MinX + MaxX) / 2, (MinY + MaxY) / 2, (MinZ + MaxZ) / 2 }; } }

            public double HalfDiagonal
            {
                get
                {
                    double x = (MaxX - MinX) / 2, y = (MaxY - MinY) / 2, z = (MaxZ - MinZ) / 2;
                    return Math.Sqrt(x * x + y * y + z * z);
                }
            }

            /// <summary>Distance from a point to this box (0 inside).</summary>
            public double DistanceTo(double x, double y, double z)
            {
                double dx = Math.Max(0, Math.Max(MinX - x, x - MaxX));
                double dy = Math.Max(0, Math.Max(MinY - y, y - MaxY));
                double dz = Math.Max(0, Math.Max(MinZ - z, z - MaxZ));
                return Math.Sqrt(dx * dx + dy * dy + dz * dz);
            }

            /// <summary>Gap between two boxes (0 when they touch or overlap).</summary>
            public double DistanceTo(Box o)
            {
                double dx = Math.Max(0, Math.Max(o.MinX - MaxX, MinX - o.MaxX));
                double dy = Math.Max(0, Math.Max(o.MinY - MaxY, MinY - o.MaxY));
                double dz = Math.Max(0, Math.Max(o.MinZ - MaxZ, MinZ - o.MaxZ));
                return Math.Sqrt(dx * dx + dy * dy + dz * dz);
            }

            public bool Finite
            {
                get
                {
                    return !(double.IsNaN(MinX) || double.IsNaN(MinY) || double.IsNaN(MinZ) || double.IsNaN(MaxX) || double.IsNaN(MaxY) || double.IsNaN(MaxZ)
                        || double.IsInfinity(MinX) || double.IsInfinity(MinY) || double.IsInfinity(MinZ) || double.IsInfinity(MaxX) || double.IsInfinity(MaxY) || double.IsInfinity(MaxZ))
                        && MaxX >= MinX && MaxY >= MinY && MaxZ >= MinZ;
                }
            }
        }

        /// <summary>A grid as the planner sees it.</summary>
        internal sealed class Grid
        {
            public long EntityId;
            public string Name;
            public Box Bounds;
            public bool IsStatic;
            public int Blocks;
            public bool Owned;
            public List<Beacon> Beacons = new List<Beacon>();
        }

        internal sealed class Beacon
        {
            public long EntityId;
            public long Owner;
            public double X, Y, Z;
            public double BroadcastRadiusM;
        }

        /// <summary>A protection sphere.</summary>
        internal sealed class Zone
        {
            public string Kind;
            public long EntityId;
            public long GridId;
            public string Name;
            public double X, Y, Z, RadiusM;

            public Dictionary<string, object> ToDictionary()
            {
                return new Dictionary<string, object>
                {
                    { "kind", Kind }, { "entityId", Id(EntityId) }, { "gridId", Id(GridId) }, { "name", Name },
                    { "center", new object[] { X, Y, Z } }, { "radiusM", RadiusM },
                };
            }
        }

        /// <summary>One candidate cell: modified voxels in one cube of one voxel map.</summary>
        internal sealed class Cell
        {
            public long VoxelId;
            public string VoxelName;
            public string VoxelKind;
            public int X, Y, Z;
            public int Size;
            public Box World;
            /// <summary>Minutes since Keen last recorded a change here; negative when unknown.</summary>
            public double AgeMinutes = -1;
            /// <summary>"keen-access" (dated by Keen this session) or "before-server-start" (a lower bound: the server's uptime).</summary>
            public string AgeSource;

            public string Id { get { return CellId(VoxelId, X, Y, Z, Size); } }
        }

        internal sealed class Decision
        {
            public string Action;
            public List<string> Reasons = new List<string>();
            public List<string> Details = new List<string>();
        }

        // ------------------------------------------------------------------
        // Zones and decisions
        // ------------------------------------------------------------------

        /// <summary>Protection spheres from the grids: owned beacons and owned stations.</summary>
        internal static List<Zone> Zones(IEnumerable<Grid> grids, Settings s)
        {
            var zones = new List<Zone>();
            foreach (Grid g in grids)
            {
                if (!g.Bounds.Finite) continue;
                if (s.ProtectBeacons)
                {
                    foreach (Beacon b in g.Beacons)
                    {
                        if (b.Owner == 0) continue;
                        double r = s.RadiusMode == "fixed" ? s.FixedRadiusM : b.BroadcastRadiusM;
                        if (double.IsNaN(r) || double.IsInfinity(r) || r < 0) r = 0;
                        r = Math.Max(r, s.MinBeaconRadiusM);
                        zones.Add(new Zone { Kind = "beacon", EntityId = b.EntityId, GridId = g.EntityId, Name = g.Name, X = b.X, Y = b.Y, Z = b.Z, RadiusM = r });
                    }
                }

                if (s.ProtectStations && g.IsStatic && g.Owned && g.Blocks >= s.MinStationBlocks)
                {
                    double[] c = g.Bounds.Center;
                    zones.Add(new Zone { Kind = "station", EntityId = g.EntityId, GridId = g.EntityId, Name = g.Name, X = c[0], Y = c[1], Z = c[2], RadiusM = s.StationRadiusM + g.Bounds.HalfDiagonal });
                }
            }

            return zones;
        }

        /// <summary>Every rule that keeps this cell. An empty list means reset.</summary>
        internal static Decision Decide(Cell cell, Settings s, List<Zone> zones, List<Grid> grids, List<double[]> characters)
        {
            var d = new Decision();
            // Missing protections fail closed: nothing is known, so nothing is reset.
            if (zones == null || grids == null || characters == null) d.Reasons.Add("protections-unknown");
            zones = zones ?? new List<Zone>();
            grids = grids ?? new List<Grid>();
            characters = characters ?? new List<double[]>();
            if (!cell.World.Finite)
            {
                d.Reasons.Add("cell-invalid");
            }

            if (cell.AgeMinutes < 0)
            {
                // Keen has no change time for it: never reset what we cannot date.
                d.Reasons.Add("age-unknown");
            }
            else if (cell.AgeMinutes < s.AgeMinutes)
            {
                d.Reasons.Add("too-recent");
                d.Details.Add("age " + Math.Floor(cell.AgeMinutes).ToString(CultureInfo.InvariantCulture) + " min");
            }

            foreach (Zone z in zones)
            {
                if (cell.World.DistanceTo(z.X, z.Y, z.Z) < z.RadiusM)
                {
                    string code = z.Kind + "-zone";
                    if (!d.Reasons.Contains(code)) d.Reasons.Add(code);
                    d.Details.Add(z.Kind + " " + Id(z.EntityId));
                }
            }

            double gridGap = Math.Max(s.GridDistanceM, MinGridDistanceM);
            foreach (Grid g in grids)
            {
                if (!g.Bounds.Finite || cell.World.DistanceTo(g.Bounds) < gridGap)
                {
                    if (!d.Reasons.Contains("near-grid")) d.Reasons.Add("near-grid");
                    d.Details.Add("grid " + Id(g.EntityId));
                }
            }

            double playerGap = Math.Max(s.PlayerDistanceM, MinPlayerDistanceM);
            foreach (double[] p in characters)
            {
                if (p == null || p.Length < 3 || cell.World.DistanceTo(p[0], p[1], p[2]) < playerGap)
                {
                    if (!d.Reasons.Contains("near-player")) d.Reasons.Add("near-player");
                }
            }

            if (d.Details.Count > 8) d.Details.RemoveRange(8, d.Details.Count - 8);
            d.Action = d.Reasons.Count == 0 ? "reset" : "protected";
            return d;
        }

        // ------------------------------------------------------------------
        // Ids and reports
        // ------------------------------------------------------------------

        internal static string Id(long value)
        {
            return value.ToString(CultureInfo.InvariantCulture);
        }

        /// <summary>A vault-safe id: v&lt;voxel&gt;-&lt;x&gt;-&lt;y&gt;-&lt;z&gt;-s&lt;size&gt; (voxel coordinates of the cell's corner).</summary>
        internal static string CellId(long voxel, int x, int y, int z, int size)
        {
            return "v" + Id(voxel) + "-" + x.ToString(CultureInfo.InvariantCulture) + "-" + y.ToString(CultureInfo.InvariantCulture)
                + "-" + z.ToString(CultureInfo.InvariantCulture) + "-s" + size.ToString(CultureInfo.InvariantCulture);
        }

        /// <summary>Parse a cell id back; false for anything malformed.</summary>
        internal static bool TryParseCellId(string id, out long voxel, out int x, out int y, out int z, out int size)
        {
            voxel = 0; x = y = z = size = 0;
            if (id == null || id.Length > 96 || !id.StartsWith("v", StringComparison.Ordinal)) return false;
            string[] parts = id.Substring(1).Split('-');
            if (parts.Length != 5 || !parts[4].StartsWith("s", StringComparison.Ordinal)) return false;
            return long.TryParse(parts[0], NumberStyles.None, CultureInfo.InvariantCulture, out voxel)
                && int.TryParse(parts[1], NumberStyles.None, CultureInfo.InvariantCulture, out x)
                && int.TryParse(parts[2], NumberStyles.None, CultureInfo.InvariantCulture, out y)
                && int.TryParse(parts[3], NumberStyles.None, CultureInfo.InvariantCulture, out z)
                && int.TryParse(parts[4].Substring(1), NumberStyles.None, CultureInfo.InvariantCulture, out size)
                && size > 0 && (size & (size - 1)) == 0 && voxel > 0;
        }

        internal static Dictionary<string, object> CellRow(Cell c, Decision d)
        {
            double[] center = c.World.Center;
            var row = new Dictionary<string, object>
            {
                { "id", c.Id }, { "voxelId", Id(c.VoxelId) }, { "voxelName", c.VoxelName }, { "voxelKind", c.VoxelKind },
                { "voxelMin", new object[] { c.X, c.Y, c.Z } }, { "sizeM", c.Size },
                { "worldMin", new object[] { c.World.MinX, c.World.MinY, c.World.MinZ } },
                { "worldMax", new object[] { c.World.MaxX, c.World.MaxY, c.World.MaxZ } },
                { "center", new object[] { center[0], center[1], center[2] } },
                { "ageMinutes", c.AgeMinutes < 0 ? null : (object)Math.Floor(c.AgeMinutes) },
                { "ageSource", c.AgeSource },
                { "volumeM3", (double)c.Size * c.Size * c.Size },
            };
            if (d != null)
            {
                row["action"] = d.Action;
                row["reasons"] = new List<object>(d.Reasons);
                if (d.Details.Count > 0) row["details"] = new List<object>(d.Details);
            }

            return row;
        }

        /// <summary>
        /// The preview: every candidate decided, counts and volumes per voxel map and per
        /// reason, the reset list capped at maxCells (in a stable order: oldest first), and
        /// a capped sample of protected cells.
        /// </summary>
        internal static Dictionary<string, object> Preview(List<Cell> cells, Settings s, List<Zone> zones, List<Grid> grids, List<double[]> characters, int protectedSample)
        {
            var decided = new List<KeyValuePair<Cell, Decision>>();
            foreach (Cell c in cells) decided.Add(new KeyValuePair<Cell, Decision>(c, Decide(c, s, zones, grids, characters)));
            decided.Sort(delegate (KeyValuePair<Cell, Decision> a, KeyValuePair<Cell, Decision> b)
            {
                int age = b.Key.AgeMinutes.CompareTo(a.Key.AgeMinutes);
                return age != 0 ? age : string.CompareOrdinal(a.Key.Id, b.Key.Id);
            });

            var reset = new List<object>();
            var kept = new List<object>();
            var byReason = new Dictionary<string, object>();
            var byVoxel = new Dictionary<string, Dictionary<string, object>>();
            long resetCount = 0, protectedCount = 0, overCap = 0;
            double resetVolume = 0, protectedVolume = 0;
            foreach (KeyValuePair<Cell, Decision> pair in decided)
            {
                Cell c = pair.Key;
                Decision d = pair.Value;
                double volume = (double)c.Size * c.Size * c.Size;
                string key = Id(c.VoxelId);
                Dictionary<string, object> v;
                if (!byVoxel.TryGetValue(key, out v))
                {
                    v = new Dictionary<string, object>
                    {
                        { "voxelId", key }, { "voxelName", c.VoxelName }, { "voxelKind", c.VoxelKind },
                        { "resetCells", 0L }, { "protectedCells", 0L }, { "resetVolumeM3", 0.0 }, { "protectedVolumeM3", 0.0 },
                    };
                    byVoxel[key] = v;
                }

                if (d.Action == "reset")
                {
                    if (resetCount < s.MaxCells)
                    {
                        reset.Add(CellRow(c, d));
                        resetCount++;
                        resetVolume += volume;
                        v["resetCells"] = (long)v["resetCells"] + 1;
                        v["resetVolumeM3"] = (double)v["resetVolumeM3"] + volume;
                    }
                    else
                    {
                        overCap++;
                    }
                }
                else
                {
                    protectedCount++;
                    protectedVolume += volume;
                    v["protectedCells"] = (long)v["protectedCells"] + 1;
                    v["protectedVolumeM3"] = (double)v["protectedVolumeM3"] + volume;
                    foreach (string r in d.Reasons) byReason[r] = (byReason.ContainsKey(r) ? (long)byReason[r] : 0L) + 1;
                    if (kept.Count < protectedSample) kept.Add(CellRow(c, d));
                }
            }

            var voxels = new List<object>();
            var keys = new List<string>(byVoxel.Keys);
            keys.Sort(StringComparer.Ordinal);
            foreach (string k in keys) voxels.Add(byVoxel[k]);
            var zoneRows = new List<object>();
            foreach (Zone z in zones) zoneRows.Add(z.ToDictionary());
            return new Dictionary<string, object>
            {
                { "schema", PreviewSchema }, { "settings", s.ToDictionary() },
                { "counts", new Dictionary<string, object>
                    {
                        { "candidates", (long)cells.Count }, { "reset", resetCount }, { "protected", protectedCount }, { "overCap", overCap },
                        { "resetVolumeM3", resetVolume }, { "protectedVolumeM3", protectedVolume },
                    } },
                { "protectedByReason", byReason }, { "voxelMaps", voxels }, { "zones", zoneRows },
                { "cells", reset }, { "protectedSample", kept },
            };
        }

        // ------------------------------------------------------------------
        // Small readers (the job's JSON arrives as JavaScriptSerializer types)
        // ------------------------------------------------------------------

        internal static double Num(Dictionary<string, object> d, string key, double fallback)
        {
            if (d == null || !d.ContainsKey(key) || d[key] == null) return fallback;
            try
            {
                double v = Convert.ToDouble(d[key], CultureInfo.InvariantCulture);
                return double.IsNaN(v) || double.IsInfinity(v) ? fallback : v;
            }
            catch (Exception)
            {
                return fallback;
            }
        }

        internal static bool Flag(Dictionary<string, object> d, string key, bool fallback)
        {
            if (d == null || !d.ContainsKey(key) || !(d[key] is bool)) return fallback;
            return (bool)d[key];
        }

        internal static double Clamp(double v, double min, double max)
        {
            return v < min ? min : (v > max ? max : v);
        }
    }
}
