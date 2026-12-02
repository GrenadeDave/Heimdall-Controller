using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Globalization;
using Sandbox.Game.Entities;
using Sandbox.Game.Entities.Cube;
using Sandbox.ModAPI;
using VRage.Game.Entity;
using VRage.Game.ModAPI;
using VRage.ModAPI;
using VRageMath;

namespace Heimdall.Native.Panel
{
    /// <summary>
    /// The My grids page's engine reads and its one engine write (a GPS
    /// marker). Game thread only. Every action re-checks ownership at the
    /// moment it runs, so a grid sold, ground down or given away between the
    /// list and the click is refused.
    /// </summary>
    internal static class PanelGrids
    {
        public const int MaxGridsScanned = 20000;

        /// <summary>Grids whose majority owner (BigOwners) is the identity. Not projections or previews.</summary>
        public static List<GridRow> Owned(long identity, Vector3D? from, out int scanned)
        {
            var rows = new List<GridRow>();
            scanned = 0;
            if (identity == 0)
            {
                return rows;
            }

            // L7-15: concealment is read, never revealed (CONCEALMENT.md 5.2).
            var conceal = ConcealSlot.Find();
            foreach (var entity in MyEntities.GetEntities())
            {
                var grid = entity as MyCubeGrid;
                if (grid == null)
                {
                    continue;
                }

                if (++scanned > MaxGridsScanned)
                {
                    break;
                }

                if (!OwnedBy(grid, identity))
                {
                    continue;
                }

                var row = Row(grid, from);
                row.Concealed = conceal != null && conceal.IsConcealed(grid.EntityId);
                rows.Add(row);
            }

            GridTable.Sort(rows);
            return rows;
        }

        public static bool OwnedBy(MyCubeGrid grid, long identity)
        {
            if (grid == null || grid.Closed || grid.MarkedForClose || grid.IsPreview || grid.Projector != null || identity == 0)
            {
                return false;
            }

            // L9-01: the sole big owner. BigOwners lists every identity tied for the
            // most owned blocks, so welding as many lights onto another player's ship
            // as they own there made it "yours" for ping (a live GPS), profile, keep
            // and fix (whose archive owner can then restore it). A tied grid now
            // answers not-your-grid to both.
            return PanelGate.SoleOwner(grid.BigOwners, identity);
        }

        /// <summary>The grid, if it exists now and the identity owns it now.</summary>
        public static MyCubeGrid Find(long entityId, long identity, out string refusal)
        {
            refusal = null;
            MyEntity entity;
            var grid = MyEntities.TryGetEntityById(entityId, out entity) ? entity as MyCubeGrid : null;
            if (grid == null || grid.Closed || grid.MarkedForClose)
            {
                refusal = "grid-gone";
                return null;
            }

            if (!OwnedBy(grid, identity))
            {
                refusal = "not-your-grid";
                return null;
            }

            return grid;
        }

        private static GridRow Row(MyCubeGrid grid, Vector3D? from)
        {
            var row = new GridRow
            {
                EntityId = grid.EntityId,
                Name = grid.DisplayName ?? string.Empty,
                Blocks = grid.BlocksCount,
                Pcu = grid.BlocksPCU,
                IsStatic = grid.IsStatic,
                IsRespawn = grid.IsRespawnGrid,
                Powered = Powered(grid)
            };
            if (from.HasValue)
            {
                row.DistanceM = Vector3D.Distance(from.Value, grid.PositionComp.WorldAABB.Center);
            }

            foreach (var block in grid.GetFatBlocks())
            {
                var beacon = block as MyBeacon;
                if (beacon != null && beacon.IsWorking)
                {
                    row.WorkingBeacons++;
                }
            }

            return row;
        }

        /// <summary>The same reading as L2's cleanup observation (CleanupOps.Powered).</summary>
        private static int Powered(MyCubeGrid grid)
        {
            try
            {
                var distributor = ((IMyCubeGrid)grid).ResourceDistributor;
                if (distributor == null)
                {
                    return 0;
                }

                var state = distributor.ResourceState;
                return state != VRage.MyResourceStateEnum.NoPower && state != VRage.MyResourceStateEnum.Disconnected &&
                       state != VRage.MyResourceStateEnum.Disrupted && state != VRage.MyResourceStateEnum.OverloadBlackout ? 1 : 0;
            }
            catch (Exception)
            {
                return -1;
            }
        }

        /// <summary>Where the player is: their character, or what they control. Null when they have no body here.</summary>
        public static Vector3D? PlayerPosition(ulong steamId)
        {
            var players = new List<IMyPlayer>();
            MyAPIGateway.Players.GetPlayers(players, p => p.SteamUserId == steamId);
            if (players.Count == 0)
            {
                return null;
            }

            var controlled = players[0].Controller != null ? players[0].Controller.ControlledEntity : null;
            if (controlled != null && controlled.Entity != null)
            {
                return controlled.Entity.GetPosition();
            }

            var character = players[0].Character;
            return character != null ? character.GetPosition() : (Vector3D?)null;
        }

        // ---- profile ------------------------------------------------------

        /// <summary>
        /// L7-14 (L4's audit): "Grid info", what the server really knows about the grid and the mechanically
        /// connected grids the same player owns: blocks and PCU by type, owner, size, static or moving,
        /// powered, distance and this server. No update-rate estimate: a timed profiler comes after 0.2.0.
        /// </summary>
        public static GridProfile Profile(MyCubeGrid root, long identity, out string meta, Vector3D? from)
        {
            return Profile(root, identity, out meta, false, from);
        }

        /// <summary>As the player's Grid info; <paramref name="rootOnly"/> reads just this grid, whoever owns it (staff inspect of an unowned grid).</summary>
        public static GridProfile Profile(MyCubeGrid root, long identity, out string meta, bool rootOnly, Vector3D? from)
        {
            var watch = Stopwatch.StartNew();
            var profile = new GridProfile();
            var grids = new List<IMyCubeGrid>();
            var group = ((IMyCubeGrid)root).GetGridGroup(GridLinkTypeEnum.Mechanical);
            if (group != null)
            {
                group.GetGrids(grids);
            }

            if (grids.Count == 0 || rootOnly)
            {
                grids.Clear();
                grids.Add(root);
            }

            foreach (var member in grids)
            {
                var grid = member as MyCubeGrid;
                if (!rootOnly && !OwnedBy(grid, identity))
                {
                    continue;
                }

                profile.Grids++;
                foreach (var block in grid.GetBlocks())
                {
                    var definition = block.BlockDefinition;
                    var fat = block.FatBlock;
                    var type = definition != null ? definition.Id.TypeId.ToString() : "Unknown";
                    var flags = fat != null ? Flags(fat.NeedsUpdate) : UpdateFlags.None;
                    if (!profile.Add(type, definition != null ? definition.PCU : 0, flags))
                    {
                        break;
                    }
                }
            }

            var physics = root.Physics;
            var speed = physics != null ? physics.LinearVelocity.Length() : 0f;
            var state = root.IsStatic ? "static" : physics == null ? "none" : physics.IsActive ? "awake" : "asleep";
            var ownerId = root.BigOwners != null && root.BigOwners.Count > 0 ? root.BigOwners[0] : 0;
            var ownerIdentity = ownerId != 0 ? Sandbox.Game.World.MySession.Static.Players.TryGetIdentity(ownerId) : null;
            var distance = from.HasValue ? Vector3D.Distance(from.Value, root.PositionComp.WorldAABB.Center) : -1;
            // L7-15: read only; Grid info and Inspect never reveal. Speed and power are not shown for a concealed grid.
            var conceal = ConcealSlot.Find();
            profile.Concealed = conceal != null && conceal.IsConcealed(root.EntityId);
            watch.Stop();
            meta = "kind=info;grids=" + N(profile.Grids) + ";blocks=" + N(profile.Blocks) + ";pcu=" + N(profile.Pcu)
                + ";programmable=" + N(profile.Programmable) + ";truncated=" + (profile.Truncated ? "1" : "0")
                + ";speed=" + Math.Round(speed, 1).ToString("0.0", CultureInfo.InvariantCulture) + ";physics=" + state
                + ";size=" + (root.GridSizeEnum == VRage.Game.MyCubeSize.Large ? "large" : "small")
                + ";powered=" + N(Powered(root)) + ";concealed=" + (profile.Concealed ? "1" : "0")
                + ";owner=" + HeimdallClient.HeimdallPanelMessage.MetaValue(GridTable.Clean(ownerIdentity != null ? ownerIdentity.DisplayName : ownerId == 0 ? "nobody" : "?", 40))
                + ";distanceM=" + (distance < 0 ? "-1" : Math.Round(distance).ToString(CultureInfo.InvariantCulture))
                + ";server=" + HeimdallClient.HeimdallPanelMessage.MetaValue(GridTable.Clean(ServerName(), 48))
                + ";name=" + HeimdallClient.HeimdallPanelMessage.MetaValue(GridTable.Clean(root.DisplayName, 64))
                + ";elapsedMs=" + watch.Elapsed.TotalMilliseconds.ToString("0.00", CultureInfo.InvariantCulture);
            return profile;
        }

        /// <summary>This server's name as players see it in the server list (the world's name when there is none).</summary>
        private static string ServerName()
        {
            try
            {
                var config = MyAPIGateway.Utilities != null ? MyAPIGateway.Utilities.ConfigDedicated : null;
                if (config != null && !string.IsNullOrEmpty(config.ServerName))
                {
                    return config.ServerName;
                }
            }
            catch (Exception)
            {
                // Fall back to the world's name.
            }

            return MyAPIGateway.Session != null ? MyAPIGateway.Session.Name ?? string.Empty : string.Empty;
        }

        public static UpdateFlags Flags(MyEntityUpdateEnum update)
        {
            var flags = UpdateFlags.None;
            if ((update & MyEntityUpdateEnum.EACH_FRAME) != 0) flags |= UpdateFlags.EachFrame;
            if ((update & MyEntityUpdateEnum.EACH_10TH_FRAME) != 0) flags |= UpdateFlags.Each10th;
            if ((update & MyEntityUpdateEnum.EACH_100TH_FRAME) != 0) flags |= UpdateFlags.Each100th;
            return flags;
        }

        private static string N(int value)
        {
            return value.ToString(CultureInfo.InvariantCulture);
        }
    }
}
