using System;
using System.Collections.Generic;
using Sandbox.Game.Entities;
using Sandbox.Game.Entities.Cube;
using Sandbox.ModAPI;
using VRage.Game.ModAPI;
using VRage.ModAPI;
using VRageMath;

namespace Heimdall.Native.Panel
{
    /// <summary>
    /// L7-02: the engine reads behind Fix ship and Convert respawn ship. Game
    /// thread only. The rules themselves are engine-free (<see cref="FixRules"/>,
    /// <see cref="KeepRules"/>).
    /// </summary>
    internal static class PanelGroup
    {
        /// <summary>L1's Fence, when loaded: true while the grid is fenced for export, mid-export or awaiting retirement.</summary>
        public const string FencedSlot = "heimdall.fence.v1.fenced";

        /// <summary>L1's Destination, when loaded: true for an arrival's grids until it is saved and bound.</summary>
        public const string ArrivingSlot = "heimdall.destination.v1.arriving";

        /// <summary>L2's job signal, when Backup publishes it: true while an archive, restore or cleanup works on the grid.</summary>
        public const string BackupBusySlot = "heimdall.backup.v1.busy";

        /// <summary>The physical group (connectors, rotors, pistons, landing gear) of a grid, root first.</summary>
        public static List<MyCubeGrid> Physical(MyCubeGrid root)
        {
            var grids = new List<MyCubeGrid>();
            var members = new List<IMyCubeGrid>();
            var group = ((IMyCubeGrid)root).GetGridGroup(GridLinkTypeEnum.Physical);
            if (group != null)
            {
                group.GetGrids(members);
            }

            grids.Add(root);
            foreach (var member in members)
            {
                var grid = member as MyCubeGrid;
                if (grid != null && !ReferenceEquals(grid, root) && !grid.Closed && !grid.MarkedForClose)
                {
                    grids.Add(grid);
                }
            }

            return grids;
        }

        public static List<long> Ids(List<MyCubeGrid> grids)
        {
            var ids = new List<long>();
            foreach (var grid in grids)
            {
                ids.Add(grid.EntityId);
            }

            return ids;
        }

        /// <summary>Everything <see cref="FixRules.Check"/> needs, read now.</summary>
        public static FixFacts Facts(List<MyCubeGrid> grids, long actorIdentity)
        {
            var facts = new FixFacts { ActorIdentity = actorIdentity };
            var fenced = AppDomain.CurrentDomain.GetData(FencedSlot) as Func<long, bool>;
            var arriving = AppDomain.CurrentDomain.GetData(ArrivingSlot) as Func<long, bool>;
            var busy = AppDomain.CurrentDomain.GetData(BackupBusySlot) as Func<long, bool>;
            var box = BoundingBoxD.CreateInvalid();
            foreach (var grid in grids)
            {
                var member = new MemberFacts
                {
                    EntityId = grid.EntityId,
                    Name = grid.DisplayName ?? string.Empty,
                    BigOwners = grid.BigOwners != null ? grid.BigOwners.ToArray() : new long[0],
                    IsRespawn = grid.IsRespawnGrid,
                    EngineTransfer = ((IMyCubeGrid)grid).IsBlockTrasferInProgress,
                    Fenced = Ask(fenced, grid.EntityId) || Ask(arriving, grid.EntityId),
                    BackupBusy = Ask(busy, grid.EntityId)
                };
                var seated = new List<long>();
                foreach (var block in grid.GetFatBlocks())
                {
                    if (!member.HasOwnableBlocks && block is MyTerminalBlock)
                    {
                        member.HasOwnableBlocks = true;
                    }

                    var controller = block as MyShipController;
                    if (controller == null)
                    {
                        continue;
                    }

                    var cockpit = controller as MyCockpit;
                    if (cockpit != null && cockpit.Pilot != null)
                    {
                        seated.Add(cockpit.Pilot.GetPlayerIdentityId());
                        continue;
                    }

                    // A remote control or a seat someone controls from elsewhere.
                    var info = controller.ControllerInfo;
                    if (info != null && info.Controller != null)
                    {
                        seated.Add(info.ControllingIdentityId);
                    }
                }

                member.Seated = seated.ToArray();
                facts.Members.Add(member);
                box.Include(grid.PositionComp.WorldAABB);
            }

            if (box.Valid)
            {
                Nearby(facts, box, actorIdentity);
            }

            return facts;
        }

        private static void Nearby(FixFacts facts, BoundingBoxD box, long actorIdentity)
        {
            var players = new List<IMyPlayer>();
            MyAPIGateway.Players.GetPlayers(players);
            var factions = MyAPIGateway.Session.Factions;
            foreach (var player in players)
            {
                var character = player.Character;
                if (character == null || character.IsDead || player.IdentityId == actorIdentity)
                {
                    continue;
                }

                var distance = box.Distance(character.GetPosition());
                if (distance > FixRules.EnemyClearanceM)
                {
                    continue;
                }

                var hostile = Hostile(factions, actorIdentity, player.IdentityId);
                facts.Nearby.Add(new NearbyPlayer { Identity = player.IdentityId, DistanceM = distance, Hostile = hostile });
            }
        }

        /// <summary>Same faction: never. Both in factions: their relation says enemies. A player with no faction is treated as hostile (the engine's default).</summary>
        public static bool Hostile(IMyFactionCollection factions, long actor, long other)
        {
            if (factions == null)
            {
                return true;
            }

            var mine = factions.TryGetPlayerFaction(actor);
            var theirs = factions.TryGetPlayerFaction(other);
            if (mine == null || theirs == null)
            {
                return true;
            }

            if (mine.FactionId == theirs.FactionId)
            {
                return false;
            }

            return factions.GetRelationBetweenFactions(mine.FactionId, theirs.FactionId) == VRage.Game.MyRelationsBetweenFactions.Enemies;
        }

        private static bool Ask(Func<long, bool> slot, long entityId)
        {
            if (slot == null)
            {
                return false;
            }

            try
            {
                return slot(entityId);
            }
            catch (Exception)
            {
                // A broken signal must not let a fix through.
                return true;
            }
        }
    }
}
