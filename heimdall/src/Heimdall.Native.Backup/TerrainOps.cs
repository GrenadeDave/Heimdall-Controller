using System;
using System.Collections;
using System.Collections.Generic;
using System.Diagnostics;
using System.Globalization;
using System.IO;
using System.Reflection;
using Sandbox.Engine.Voxels;
using Sandbox.Game.Entities;
using Sandbox.ModAPI;
using VRage.Game.ModAPI;
using VRage.Library.Utils;
using VRage.ModAPI;
using VRage.Voxels;
using VRageMath;

namespace Heimdall.Native.Backup
{
    /// <summary>
    /// Terrain (voxel) reset on the game thread, slice J (L2-11). The rules are in
    /// <see cref="TerrainPlanner"/>; this file only reads the world and calls Keen.
    ///
    ///   terrain-preview   find modified cells, decide each, report (changes nothing)
    ///   terrain-apply     for each cell the operator approved from a preview: recheck it
    ///                     live (still modified, every rule still lets it go), then
    ///                     revert it with Keen's own voxel-hand revert, verify, and log it
    ///   terrain-lab-setup (lab only) a procedural asteroid near a beacon, with holes cut
    ///
    /// How cells are found: the whole storage is split down to cellSizeM cubes,
    /// descending only where Keen reports data that differs from the generator
    /// (MyStorageBase.IsRangeModified), so the cost follows the changed volume. A cube's
    /// age comes from Keen's access grid (MyStorageBase.AccessEnumerator, the record
    /// Keen's own trash-removal voxel revertor walks) for writes since the server
    /// started; older changes are dated by the server's uptime, a lower bound (see
    /// CellAge). The access grid alone is not enough: Keen does not reload it from a save.
    ///
    /// How a cell is reset: MyVoxelBase.RequestVoxelOperationBox(..., OperationType.Revert),
    /// the admin voxel hand's revert. On the server it checks the box holds no character
    /// or moving grid (Keen's CanPlaceInArea), broadcasts the operation to connected
    /// clients and calls MyVoxelGenerator.RevertShape, which deletes the stored data so
    /// the generator's shape and ore come back. Only voxel maps with a generator (planets,
    /// procedural asteroids) can be reverted; others are reported and skipped.
    /// </summary>
    internal sealed partial class BackupRunner
    {
        private const int TerrainRangeChecksPerSlice = 4000;
        private const int TerrainRangeCheckCap = 2000000;
        private const int TerrainCandidateCap = 50000;
        private const int TerrainVerifyFrames = 300;
        /// <summary>How long the networked voxel-hand revert gets before the exact range finishes it.</summary>
        private const int TerrainHandFrames = 120;
        private const int TerrainRefreshFrames = 60;

        private static FieldInfo _shapeInProgress;
        private static List<Dictionary<string, object>> _lastTerrainResets;
        private static long _labVoxelId;
        private static readonly List<object> _labHolePoints = new List<object>();

        // ------------------------------------------------------------------
        // terrain-preview
        // ------------------------------------------------------------------

        private IEnumerator TerrainPreview(Dictionary<string, object> command, Dictionary<string, object> result)
        {
            TerrainPlanner.Settings settings = TerrainPlanner.Settings.From(command.ContainsKey("settings") ? command["settings"] as Dictionary<string, object> : null);
            var watch = Stopwatch.StartNew();
            var cells = new List<TerrainPlanner.Cell>();
            var skipped = new List<object>();
            var counters = new int[2];
            var maps = new List<IMyVoxelBase>();
            MyAPIGateway.Session.VoxelMaps.GetInstances(maps, voxel => true);
            bool truncated = false;
            foreach (IMyVoxelBase map in maps)
            {
                string why;
                MyVoxelBase voxel;
                MyStorageBase storage;
                if (!Revertable(map, out voxel, out storage, out why))
                {
                    skipped.Add(new Dictionary<string, object> { { "voxelId", Id(map.EntityId) }, { "voxelName", map.StorageName }, { "reason", why } });
                    continue;
                }

                IEnumerator walk = WalkModified(voxel, storage, settings.CellSizeM, cells, counters);
                while (walk.MoveNext()) yield return null;
                if (counters[0] >= TerrainRangeCheckCap || cells.Count >= TerrainCandidateCap)
                {
                    truncated = true;
                    break;
                }
            }

            List<TerrainPlanner.Grid> grids;
            List<double[]> characters;
            ReadProtections(out grids, out characters);
            List<TerrainPlanner.Zone> zones = TerrainPlanner.Zones(grids, settings);
            Dictionary<string, object> preview = TerrainPlanner.Preview(cells, settings, zones, grids, characters, 200);
            preview["jobId"] = Vault.Str(command, "jobId");
            preview["voxelMapsSeen"] = maps.Count;
            preview["voxelMapsSkipped"] = skipped;
            preview["gridsSeen"] = grids.Count;
            preview["charactersSeen"] = characters.Count;
            preview["rangeChecks"] = counters[0];
            preview["truncated"] = truncated;
            preview["scanMs"] = watch.Elapsed.TotalMilliseconds;
            preview["mechanism"] = "keen-voxel-hand-revert";
            _lastTerrainResets = new List<Dictionary<string, object>>();
            foreach (object row in (List<object>)preview["cells"]) _lastTerrainResets.Add(new Dictionary<string, object> { { "id", ((Dictionary<string, object>)row)["id"] } });
            result["terrain"] = preview;
            var counts = (Dictionary<string, object>)preview["counts"];
            _log("terrain-preview", new[] { "candidates", Convert.ToString(counts["candidates"], CultureInfo.InvariantCulture), "reset", Convert.ToString(counts["reset"], CultureInfo.InvariantCulture), "protected", Convert.ToString(counts["protected"], CultureInfo.InvariantCulture) });
            result["outcome"] = "previewed";
        }

        /// <summary>True when Keen can revert this voxel map to its generator.</summary>
        private static bool Revertable(IMyVoxelBase map, out MyVoxelBase voxel, out MyStorageBase storage, out string why)
        {
            voxel = map as MyVoxelBase;
            storage = null;
            why = null;
            if (voxel == null || voxel.Closed || voxel.MarkedForClose) { why = "closed"; return false; }
            if (voxel.RootVoxel != voxel) { why = "not-root"; return false; }
            if (voxel.BoulderInfo.HasValue) { why = "boulder"; return false; }
            storage = voxel.Storage as MyStorageBase;
            if (storage == null) { why = "no-storage"; return false; }
            if (storage.DataProvider == null) { why = "no-generator"; return false; }
            MatrixD m = voxel.WorldMatrix;
            if (!Near(m.Right, Vector3D.Right) || !Near(m.Up, Vector3D.Up) || !Near(m.Backward, Vector3D.Backward)) { why = "rotated"; return false; }
            return true;
        }

        private static bool Near(Vector3D a, Vector3D b)
        {
            return Vector3D.DistanceSquared(a, b) < 1e-9;
        }

        /// <summary>The access-grid LOD exactly as MyStorageBase.AccessReset computes it.</summary>
        private static int AccessLod(Vector3I size)
        {
            int bits = 0;
            while (size != Vector3I.Zero)
            {
                size >>= 1;
                bits++;
            }

            return Math.Min(bits - 1, 10);
        }

        private static Dictionary<Vector3I, double> AccessAges(MyStorageBase storage)
        {
            var ages = new Dictionary<Vector3I, double>();
            MyTimeSpan now = MyTimeSpan.FromTicks(Stopwatch.GetTimestamp());
            IEnumerator<KeyValuePair<Vector3I, MyTimeSpan>> e = storage.AccessEnumerator;
            while (e.MoveNext()) ages[e.Current.Key] = Math.Max(0, (now - e.Current.Value).Minutes);
            return ages;
        }

        /// <summary>
        /// How old a cell's change is, at least. Keen records the time of every write on
        /// the access-grid node it passes (MyOctreeStorage.WriteRangeOps.Init runs on every
        /// visited node), so a covering record dates a change made since the server started.
        /// After a load Keen keeps no usable record (LoadAccess compares node levels that
        /// never equal the access level), so with no record the change was already on disk
        /// when this server started: its age is at least the server's uptime.
        /// </summary>
        private static double CellAge(Dictionary<Vector3I, double> ages, int lod, Vector3I min, out string source)
        {
            double age;
            if (ages.TryGetValue(min >> lod, out age))
            {
                source = "keen-access";
                return age;
            }

            source = "before-server-start";
            return Math.Max(0, (DateTime.Now - Process.GetCurrentProcess().StartTime).TotalMinutes);
        }

        /// <summary>Walk the whole storage down to cell size, descending only where Keen reports changes.</summary>
        private static IEnumerator WalkModified(MyVoxelBase voxel, MyStorageBase storage, int cellSize, List<TerrainPlanner.Cell> cells, int[] counters)
        {
            Dictionary<Vector3I, double> ages = AccessAges(storage);
            int lod = AccessLod(storage.Size);
            Vector3I size = storage.Size;
            int root = 1;
            while (root < size.X || root < size.Y || root < size.Z) root <<= 1;
            string kind = voxel is MyPlanet ? "planet" : "asteroid";
            int slice = 0;
            var stack = new Stack<KeyValuePair<Vector3I, int>>();
            stack.Push(new KeyValuePair<Vector3I, int>(Vector3I.Zero, root));
            while (stack.Count > 0)
            {
                KeyValuePair<Vector3I, int> node = stack.Pop();
                Vector3I min = node.Key;
                int s = node.Value;
                if (min.X >= size.X || min.Y >= size.Y || min.Z >= size.Z) continue;
                Vector3I max = Vector3I.Min(min + new Vector3I(s - 1), size - 1);
                var range = new BoundingBoxI(min, max);
                counters[0]++;
                if (++slice >= TerrainRangeChecksPerSlice)
                {
                    slice = 0;
                    yield return null;
                }

                if (!storage.IsRangeModified(ref range)) continue;
                if (s <= cellSize)
                {
                    string source;
                    double age = CellAge(ages, lod, min, out source);
                    TerrainPlanner.Cell cell = MakeCell(voxel, kind, min, s, age);
                    cell.AgeSource = source;
                    cells.Add(cell);
                    if (cells.Count >= TerrainCandidateCap) yield break;
                    continue;
                }

                if (counters[0] >= TerrainRangeCheckCap) yield break;
                int h = s / 2;
                for (int i = 7; i >= 0; i--)
                {
                    stack.Push(new KeyValuePair<Vector3I, int>(min + new Vector3I((i & 1) * h, ((i >> 1) & 1) * h, ((i >> 2) & 1) * h), h));
                }
            }
        }

        private static TerrainPlanner.Cell MakeCell(MyVoxelBase voxel, string kind, Vector3I min, int size, double ageMinutes)
        {
            // voxel = world - PositionLeftBottomCorner + StorageMin (MyVoxelGenerator.WorldAABBToVoxelStorageMinMax, unrotated).
            Vector3D origin = voxel.PositionLeftBottomCorner - new Vector3D(voxel.StorageMin);
            Vector3D lo = origin + new Vector3D(min);
            Vector3D hi = lo + new Vector3D(size);
            return new TerrainPlanner.Cell
            {
                VoxelId = voxel.EntityId, VoxelName = voxel.StorageName, VoxelKind = kind,
                X = min.X, Y = min.Y, Z = min.Z, Size = size, AgeMinutes = ageMinutes,
                World = new TerrainPlanner.Box(lo.X, lo.Y, lo.Z, hi.X, hi.Y, hi.Z),
            };
        }

        /// <summary>Grids (bounds, beacons, ownership) and every character position, read now.</summary>
        private static void ReadProtections(out List<TerrainPlanner.Grid> grids, out List<double[]> characters)
        {
            grids = new List<TerrainPlanner.Grid>();
            characters = new List<double[]>();
            var entities = new HashSet<IMyEntity>();
            MyAPIGateway.Entities.GetEntities(entities, e => e is IMyCubeGrid || e is IMyCharacter);
            foreach (IMyEntity entity in entities)
            {
                if (entity.Closed || entity.MarkedForClose) continue;
                var character = entity as IMyCharacter;
                if (character != null)
                {
                    Vector3D p = entity.GetPosition();
                    characters.Add(new[] { p.X, p.Y, p.Z });
                    continue;
                }

                var grid = entity as MyCubeGrid;
                if (grid == null || grid.IsPreview) continue;
                BoundingBoxD box = grid.PositionComp.WorldAABB;
                var row = new TerrainPlanner.Grid
                {
                    EntityId = grid.EntityId, Name = grid.DisplayName, IsStatic = grid.IsStatic, Blocks = grid.BlocksCount,
                    Owned = grid.BigOwners.Count > 0 && grid.BigOwners[0] != 0,
                    Bounds = new TerrainPlanner.Box(box.Min.X, box.Min.Y, box.Min.Z, box.Max.X, box.Max.Y, box.Max.Z),
                };
                foreach (MyCubeBlock block in grid.GetFatBlocks())
                {
                    var beacon = block as Sandbox.ModAPI.Ingame.IMyBeacon;
                    if (beacon == null) continue;
                    Vector3D p = block.PositionComp.GetPosition();
                    row.Beacons.Add(new TerrainPlanner.Beacon { EntityId = block.EntityId, Owner = block.OwnerId, X = p.X, Y = p.Y, Z = p.Z, BroadcastRadiusM = beacon.Radius });
                }

                grids.Add(row);
            }

            // Online players' own positions too (a seated pilot is inside a grid; already near-grid).
            var players = new List<IMyPlayer>();
            MyAPIGateway.Players.GetPlayers(players);
            foreach (IMyPlayer player in players)
            {
                if (player.Controller == null || player.Controller.ControlledEntity == null) continue;
                Vector3D p = player.GetPosition();
                characters.Add(new[] { p.X, p.Y, p.Z });
            }
        }

        // ------------------------------------------------------------------
        // terrain-apply
        // ------------------------------------------------------------------

        private IEnumerator TerrainApply(Dictionary<string, object> command, Dictionary<string, object> result)
        {
            TerrainPlanner.Settings settings = TerrainPlanner.Settings.From(command.ContainsKey("settings") ? command["settings"] as Dictionary<string, object> : null);
            string jobId = Vault.Str(command, "jobId") ?? "lab";
            List<Dictionary<string, object>> wanted = Vault.List(command, "cells");
            // Lab only (the command file): apply the reset cells of this boot's last preview.
            if (Vault.Bool(command, "lastPreview") && _lastTerrainResets != null) wanted = _lastTerrainResets;
            if (wanted.Count == 0) { Refuse(result, "no-cells", "the apply names no cells"); yield break; }
            if (wanted.Count > TerrainPlanner.MaxCellsCap) { Refuse(result, "too-many-cells", wanted.Count.ToString(CultureInfo.InvariantCulture)); yield break; }
            string logDir = Path.Combine(_root, "terrain");
            Directory.CreateDirectory(logDir);
            string logPath = Path.Combine(logDir, "resets.jsonl");
            var rows = new List<object>();
            var tally = new Dictionary<string, int>();
            var ages = new Dictionary<long, Dictionary<Vector3I, double>>();
            List<TerrainPlanner.Grid> grids = null;
            List<double[]> characters = null;
            List<TerrainPlanner.Zone> zones = null;
            long refreshedAt = 0;
            double resetVolume = 0;
            foreach (Dictionary<string, object> entry in wanted)
            {
                string id = Vault.Str(entry, "id");
                var row = new Dictionary<string, object> { { "id", id } };
                rows.Add(row);
                long voxelId;
                int x, y, z, size;
                if (!TerrainPlanner.TryParseCellId(id, out voxelId, out x, out y, out z, out size) || size > 1024)
                {
                    Count(tally, row, "invalid-cell", null);
                    continue;
                }

                IMyEntity entity;
                string why;
                MyVoxelBase voxel;
                MyStorageBase storage;
                if (!MyAPIGateway.Entities.TryGetEntityById(voxelId, out entity) || !(entity is IMyVoxelBase) || !Revertable((IMyVoxelBase)entity, out voxel, out storage, out why))
                {
                    Count(tally, row, "voxel-unavailable", null);
                    continue;
                }

                var min = new Vector3I(x, y, z);
                Vector3I max = Vector3I.Min(min + new Vector3I(size - 1), storage.Size - 1);
                var range = new BoundingBoxI(min, max);
                if (!storage.IsRangeModified(ref range))
                {
                    Count(tally, row, "already-pristine", null);
                    continue;
                }

                // Fresh protections: grids and players move. Re-read at most every second.
                if (zones == null || Frame() - refreshedAt >= TerrainRefreshFrames)
                {
                    ReadProtections(out grids, out characters);
                    zones = TerrainPlanner.Zones(grids, settings);
                    refreshedAt = Frame();
                }

                Dictionary<Vector3I, double> voxelAges;
                if (!ages.TryGetValue(voxelId, out voxelAges))
                {
                    voxelAges = AccessAges(storage);
                    ages[voxelId] = voxelAges;
                }

                string ageSource;
                double age = CellAge(voxelAges, AccessLod(storage.Size), min, out ageSource);
                TerrainPlanner.Cell cell = MakeCell(voxel, voxel is MyPlanet ? "planet" : "asteroid", min, size, age);
                cell.AgeSource = ageSource;
                row["ageSource"] = ageSource;
                TerrainPlanner.Decision decision = TerrainPlanner.Decide(cell, settings, zones, grids, characters);
                row["ageMinutes"] = cell.AgeMinutes < 0 ? null : (object)Math.Floor(cell.AgeMinutes);
                if (decision.Action != "reset")
                {
                    Count(tally, row, "protected", decision.Reasons);
                    continue;
                }

                // Keen's own revert, networked: the same call the admin voxel hand makes.
                // Inset by a quarter voxel so Floor/Ceiling land exactly on the cell's voxels.
                var box = new BoundingBoxD(new Vector3D(cell.World.MinX, cell.World.MinY, cell.World.MinZ) + 0.25, new Vector3D(cell.World.MaxX, cell.World.MaxY, cell.World.MaxZ) - 0.25);
                IEnumerator idle = WaitShapeIdle(voxel);
                while (idle.MoveNext()) yield return null;
                var watch = Stopwatch.StartNew();
                voxel.RequestVoxelOperationBox(box, MatrixD.Identity, 0, MyVoxelBase.OperationType.Revert);
                int frames = 0;
                while (storage.IsRangeModified(ref range) && frames < TerrainHandFrames)
                {
                    frames++;
                    yield return null;
                }

                row["path"] = "voxel-hand";
                if (storage.IsRangeModified(ref range))
                {
                    // Not all of the cell came back. Keen's RevertShape clamps to the storage and
                    // then shrinks the range by one voxel (min at least 1, max - 1), so a cell on
                    // the map's boundary keeps a one-voxel shell and its 16-voxel leaves stay
                    // modified (L2-11 run terrain08); Keen also refuses a box holding a character
                    // or a moving grid, and drops a request while another shape runs on the map.
                    // The rules above already passed, so finish with the exact range, as Keen's
                    // own trash revertor does (MyStorageBase.AccessDelete -> DeleteRange). This
                    // part is server-side: connected clients see it once they reload the map.
                    // DeleteRange's maximum is exclusive at leaf level (DeleteRangeOps.LeafOp:
                    // exclusiveMax = Max >> 4), so pass min + size as AccessDelete does; an
                    // inclusive max skips the last 16-voxel leaf on every axis (run terrain09).
                    Vector3I end = min + new Vector3I(size);
                    ((IMyStorage)storage).DeleteRange(MyStorageDataTypeFlags.ContentAndMaterial, min, end, false);
                    storage.NotifyChanged(min, end, MyStorageDataTypeFlags.ContentAndMaterial);
                    row["path"] = "voxel-hand+exact-range";
                    int more = 0;
                    while (storage.IsRangeModified(ref range) && more < TerrainVerifyFrames)
                    {
                        more++;
                        yield return null;
                    }

                    frames += more;
                }

                row["frames"] = frames;
                row["wallMs"] = watch.Elapsed.TotalMilliseconds;
                bool done = !storage.IsRangeModified(ref range);
                Count(tally, row, done ? "reset" : "revert-not-applied", null);
                if (done) resetVolume += (double)size * size * size;
                var line = new Dictionary<string, object>
                {
                    { "schema", "heimdall.terrain.reset/1" }, { "unixMs", NowMs() }, { "jobId", jobId }, { "cell", id },
                    { "voxelId", Id(voxelId) }, { "voxelName", voxel.StorageName }, { "worldMin", TerrainPlanner.CellRow(cell, null)["worldMin"] },
                    { "worldMax", TerrainPlanner.CellRow(cell, null)["worldMax"] }, { "ageMinutes", row["ageMinutes"] }, { "outcome", row["outcome"] },
                    { "mechanism", "keen-voxel-hand-revert" }, { "path", row["path"] },
                };
                File.AppendAllText(logPath, BackupPlugin.Json(line) + "\n");
                _log("terrain-reset", new[] { "cell", id, "outcome", Vault.Str(row, "outcome") });
            }

            var counts = new Dictionary<string, object> { { "requested", wanted.Count }, { "resetVolumeM3", resetVolume } };
            foreach (KeyValuePair<string, int> pair in tally) counts[pair.Key] = pair.Value;
            result["terrain"] = new Dictionary<string, object>
            {
                { "schema", TerrainPlanner.ApplySchema }, { "jobId", jobId }, { "settings", settings.ToDictionary() },
                { "counts", counts }, { "cells", rows }, { "log", logPath }, { "mechanism", "keen-voxel-hand-revert" },
            };
            result["outcome"] = tally.ContainsKey("revert-not-applied") || tally.ContainsKey("invalid-cell") ? "partial" : "applied";
        }

        private static void Count(Dictionary<string, int> tally, Dictionary<string, object> row, string outcome, List<string> reasons)
        {
            row["outcome"] = outcome;
            if (reasons != null) row["reasons"] = new List<object>(reasons);
            int n;
            tally.TryGetValue(outcome, out n);
            tally[outcome] = n + 1;
        }

        /// <summary>Lab only: voxel content at world points of one voxel map ({voxelId, points}).</summary>
        private IEnumerator VoxelContent(Dictionary<string, object> command, Dictionary<string, object> result)
        {
            long voxelId = _labVoxelId;
            IMyEntity entity;
            bool lab = Vault.Bool(command, "lab");
            if ((!lab && !long.TryParse(Vault.Str(command, "voxelId"), out voxelId)) || !MyAPIGateway.Entities.TryGetEntityById(voxelId, out entity) || !(entity is MyVoxelBase))
            {
                Refuse(result, "voxel-unavailable", Vault.Str(command, "voxelId"));
                yield break;
            }

            var voxel = (MyVoxelBase)entity;
            var storage = voxel.Storage as MyStorageBase;
            var values = new List<object>();
            var points = lab ? _labHolePoints : (command.ContainsKey("points") ? command["points"] as System.Collections.IEnumerable : null);
            if (points != null)
            {
                foreach (object item in points)
                {
                    var xyz = new List<double>();
                    foreach (object v in (System.Collections.IEnumerable)item) xyz.Add(Convert.ToDouble(v, CultureInfo.InvariantCulture));
                    values.Add(ContentAt(voxel, storage, new Vector3D(xyz[0], xyz[1], xyz[2])));
                }
            }

            var whole = new BoundingBoxI(Vector3I.Zero, storage.Size - 1);
            result["contents"] = values;
            result["storageModified"] = storage.IsRangeModified(ref whole);
            result["outcome"] = "ok";
        }

        /// <summary>World positions of every sample at this LOD whose content is at least half full.</summary>
        private static List<Vector3D> SolidPoints(MyVoxelBase voxel, MyStorageBase storage, int lod)
        {
            var points = new List<Vector3D>();
            Vector3I size = storage.Size >> lod;
            var data = new MyStorageData();
            data.Resize(size);
            storage.ReadRange(data, MyStorageDataTypeFlags.Content, lod, Vector3I.Zero, size - 1);
            Vector3D origin = voxel.PositionLeftBottomCorner - new Vector3D(voxel.StorageMin);
            double step = 1 << lod;
            for (int z = 0; z < size.Z; z++)
                for (int y = 0; y < size.Y; y++)
                    for (int x = 0; x < size.X; x++)
                        if (data.Content(x, y, z) > 127) points.Add(origin + new Vector3D((x + 0.5) * step, (y + 0.5) * step, (z + 0.5) * step));
            return points;
        }

        /// <summary>Voxel content (0 empty .. 255 full) at a world point, read at LOD 0.</summary>
        private static int ContentAt(MyVoxelBase voxel, MyStorageBase storage, Vector3D world)
        {
            Vector3D local = world - voxel.PositionLeftBottomCorner + new Vector3D(voxel.StorageMin);
            var v = new Vector3I((int)Math.Floor(local.X), (int)Math.Floor(local.Y), (int)Math.Floor(local.Z));
            if (v.X < 0 || v.Y < 0 || v.Z < 0 || v.X >= storage.Size.X || v.Y >= storage.Size.Y || v.Z >= storage.Size.Z) return -1;
            var data = new MyStorageData();
            data.Resize(Vector3I.One);
            storage.ReadRange(data, MyStorageDataTypeFlags.Content, 0, v, v);
            return data.Content(0);
        }

        /// <summary>Keen drops a voxel operation while the previous one on the same map is still running.</summary>
        private static IEnumerator WaitShapeIdle(MyVoxelBase voxel)
        {
            if (_shapeInProgress == null) _shapeInProgress = typeof(MyVoxelBase).GetField("m_voxelShapeInProgress", BindingFlags.Instance | BindingFlags.NonPublic);
            for (int i = 0; i < 600; i++)
            {
                if (_shapeInProgress == null)
                {
                    if (i >= 2) yield break;
                }
                else if (!(bool)_shapeInProgress.GetValue(voxel))
                {
                    yield break;
                }

                yield return null;
            }
        }

        // ------------------------------------------------------------------
        // terrain-lab-setup (lab only, reachable only through the lab command file)
        // ------------------------------------------------------------------

        /// <summary>
        /// A deterministic fixture (L2-11, after five runs lost to procedural rock): a copy of
        /// the world's own generator-backed asteroid storage (Keen can revert only voxels with
        /// a generator), placed offsetM past the first owned beacon's grid along +X, away from
        /// every grid. Three holes are cut at solid voxels the storage reads back (LOD 0
        /// content above 0 before the cut, 0 after): "near" (toward the beacon), "far" and
        /// "side". The outcome is "ok" only when every hole is verified; a later save op
        /// keeps it.
        /// </summary>
        private IEnumerator TerrainLabSetup(Dictionary<string, object> command, Dictionary<string, object> result)
        {
            double offset = TerrainPlanner.Num(command, "offsetM", 400);
            float hole = (float)TerrainPlanner.Num(command, "holeRadiusM", 6);
            List<TerrainPlanner.Grid> grids;
            List<double[]> characters;
            ReadProtections(out grids, out characters);
            TerrainPlanner.Beacon anchor = null;
            TerrainPlanner.Grid anchorGrid = null;
            foreach (TerrainPlanner.Grid g in grids)
            {
                foreach (TerrainPlanner.Beacon b in g.Beacons)
                {
                    if (b.Owner != 0 && (anchor == null || g.Blocks > anchorGrid.Blocks)) { anchor = b; anchorGrid = g; }
                }
            }

            if (anchor == null) { Refuse(result, "no-owned-beacon", "the lab world needs one owned beacon"); yield break; }
            var beacon = new Vector3D(anchor.X, anchor.Y, anchor.Z);

            // The source: the first revertable voxel map, read from its own storage.
            var maps = new List<IMyVoxelBase>();
            MyAPIGateway.Session.VoxelMaps.GetInstances(maps, voxel => true);
            MyVoxelBase source = null;
            MyStorageBase sourceStorage = null;
            foreach (IMyVoxelBase m in maps)
            {
                string why;
                MyVoxelBase v;
                MyStorageBase st;
                if (Revertable(m, out v, out st, out why)) { source = v; sourceStorage = st; break; }
            }

            if (source == null) { Refuse(result, "no-generator-voxel", "the lab world needs one voxel map with a generator"); yield break; }
            byte[] bytes;
            sourceStorage.Save(out bytes);
            IMyStorage copyStorage = MyAPIGateway.Session.VoxelMaps.CreateStorage(bytes);
            var labStorage = copyStorage as MyStorageBase;
            result["source"] = new Dictionary<string, object> { { "voxelId", Id(source.EntityId) }, { "storageName", source.StorageName }, { "bytes", bytes.Length } };
            if (labStorage == null || labStorage.DataProvider == null) { Refuse(result, "copy-has-no-generator", labStorage == null ? "not a MyStorageBase" : "DataProvider null"); yield break; }
            Vector3D sizeM = new Vector3D(labStorage.Size);
            Vector3D center = new Vector3D(anchorGrid.Bounds.MaxX, beacon.Y, beacon.Z) + new Vector3D(offset + sizeM.X / 2, 0, 0);
            IMyVoxelMap map = MyAPIGateway.Session.VoxelMaps.CreateVoxelMap("HeimdallTerrainLab", copyStorage, center - sizeM / 2, 0);
            if (map == null) { Refuse(result, "voxel-map-not-created", null); yield break; }
            for (int i = 0; i < 60; i++) yield return null;
            var labVoxel = (MyVoxelBase)map;
            center = labVoxel.PositionLeftBottomCorner + sizeM / 2;
            result["generator"] = labStorage.DataProvider.GetType().Name;
            result["storageSize"] = new object[] { labStorage.Size.X, labStorage.Size.Y, labStorage.Size.Z };
            result["leftBottomCorner"] = new object[] { labVoxel.PositionLeftBottomCorner.X, labVoxel.PositionLeftBottomCorner.Y, labVoxel.PositionLeftBottomCorner.Z };
            var labBox = new TerrainPlanner.Box(labVoxel.PositionLeftBottomCorner.X, labVoxel.PositionLeftBottomCorner.Y, labVoxel.PositionLeftBottomCorner.Z,
                labVoxel.PositionLeftBottomCorner.X + sizeM.X, labVoxel.PositionLeftBottomCorner.Y + sizeM.Y, labVoxel.PositionLeftBottomCorner.Z + sizeM.Z);
            double nearestGrid = double.MaxValue;
            foreach (TerrainPlanner.Grid g in grids) nearestGrid = Math.Min(nearestGrid, g.Bounds.DistanceTo(labBox));
            result["nearestGridM"] = nearestGrid;

            // Where the rock is: the storage read back at LOD 2 (one sample per 4 voxels).
            List<Vector3D> solid = SolidPoints(labVoxel, labStorage, 2);
            result["solidSamples"] = solid.Count;
            var directions = new[]
            {
                new KeyValuePair<string, Vector3D>("near", new Vector3D(-1, 0, 0)),
                new KeyValuePair<string, Vector3D>("far", new Vector3D(1, 0, 0)),
                new KeyValuePair<string, Vector3D>("side", Vector3D.Normalize(new Vector3D(1, 0.7, 0))),
            };
            var holes = new List<object>();
            bool verified = solid.Count > 0;
            foreach (KeyValuePair<string, Vector3D> direction in directions)
            {
                // The solid sample furthest along this direction, then the most solid LOD-0 voxel in it.
                Vector3D pick = center;
                double best = double.MinValue;
                foreach (Vector3D p in solid)
                {
                    double along = Vector3D.Dot(p - center, direction.Value) - 0.25 * Vector3D.Reject(p - center, direction.Value).Length();
                    if (along > best) { best = along; pick = p; }
                }

                Vector3D point = pick;
                int before = -1;
                for (int dz = -2; dz <= 1; dz++)
                    for (int dy = -2; dy <= 1; dy++)
                        for (int dx = -2; dx <= 1; dx++)
                        {
                            Vector3D probe = pick + new Vector3D(dx + 0.5, dy + 0.5, dz + 0.5);
                            int c = ContentAt(labVoxel, labStorage, probe);
                            if (c > before) { before = c; point = probe; }
                        }

                IMyVoxelShapeSphere sphere = MyAPIGateway.Session.VoxelMaps.GetSphereVoxelHand();
                sphere.Center = point;
                sphere.Radius = hole;
                MyAPIGateway.Session.VoxelMaps.CutOutShape(map, sphere);
                for (int i = 0; i < 30; i++) yield return null;
                int after = ContentAt(labVoxel, labStorage, point);
                Vector3D local = point - labVoxel.PositionLeftBottomCorner + new Vector3D(labVoxel.StorageMin);
                var at = new Vector3I((int)Math.Floor(local.X), (int)Math.Floor(local.Y), (int)Math.Floor(local.Z));
                var around = new BoundingBoxI(Vector3I.Max(Vector3I.Zero, at - 2), Vector3I.Min(labStorage.Size - 1, at + 2));
                bool modified = labStorage.IsRangeModified(ref around);
                bool ok = before > 0 && after == 0 && modified;
                verified &= ok;
                holes.Add(new Dictionary<string, object>
                {
                    { "name", direction.Key }, { "center", new object[] { point.X, point.Y, point.Z } }, { "radiusM", hole },
                    { "contentBefore", before }, { "contentAfter", after }, { "rangeModifiedAfter", modified }, { "verified", ok },
                    { "distanceToBeaconM", Vector3D.Distance(point, beacon) },
                    { "distanceToGridM", anchorGrid.Bounds.DistanceTo(point.X, point.Y, point.Z) },
                });
            }

            labVoxel.Save = true;
            _labVoxelId = map.EntityId;
            _labHolePoints.Clear();
            foreach (Dictionary<string, object> h in holes) _labHolePoints.Add(h["center"]);
            result["voxelId"] = Id(map.EntityId);
            result["storageName"] = map.StorageName;
            result["center"] = new object[] { center.X, center.Y, center.Z };
            result["beacon"] = new Dictionary<string, object> { { "entityId", Id(anchor.EntityId) }, { "gridId", Id(anchorGrid.EntityId) }, { "position", new object[] { beacon.X, beacon.Y, beacon.Z } }, { "broadcastRadiusM", anchor.BroadcastRadiusM } };
            result["holes"] = holes;
            result["outcome"] = verified ? "ok" : "fixture-unverified";
        }
    }
}
