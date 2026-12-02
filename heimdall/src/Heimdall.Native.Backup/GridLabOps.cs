using System;
using System.Collections;
using System.Collections.Generic;
using System.Globalization;
using Sandbox.Game.Entities;
using Sandbox.ModAPI;
using VRage.Game;
using VRage.Game.ModAPI;
using VRage.ModAPI;
using VRageMath;

namespace Heimdall.Native.Backup
{
    /// <summary>
    /// L2-28 lab op (live proof only, never outside the lab command file): sets up the
    /// capture-all and exemption cases on a dedicated server with no players.
    ///
    /// The anchor is the world's largest grid (as economy-setup picks it), the grid with the
    /// most large connectors (anchorSelect "connectors"), or the grid named by anchorId. The
    /// op can:
    ///  - move up to dockShips small ships in front of free anchor connectors and connect
    ///    them (Green Station has no docked ships, and its largest grid has no connectors);
    ///  - dock ("connect") or undock ("disconnect") the ships sitting at the anchor's
    ///    connectors, and give the docked ships to the world's player identity;
    ///  - give the anchor's mechanical group to an NPC faction (owned and built by its
    ///    founder, like an NPC-spawned grid) or to the player, and rename the anchor;
    ///  - give the smallest other groups to the player, and rename the first of them;
    ///  - put the player in a player faction with a given tag.
    /// </summary>
    internal sealed partial class BackupRunner
    {
        private IEnumerator GridLab(Dictionary<string, object> command, Dictionary<string, object> result)
        {
            string connect = Vault.Str(command, "connect") ?? "keep";
            string anchorOwner = Vault.Str(command, "anchorOwner") ?? "keep";
            string dockedOwner = Vault.Str(command, "dockedOwner") ?? "keep";
            string anchorName = Vault.Str(command, "anchorName");
            string playerGridName = Vault.Str(command, "playerGridName");
            string playerTag = Vault.Str(command, "playerFactionTag");
            int givePlayers = (int)TerrainPlanner.Clamp(TerrainPlanner.Num(command, "givePlayers", 0), 0, 5);
            IMyFactionCollection factions = MyAPIGateway.Session.Factions;

            string anchorSelect = Vault.Str(command, "anchorSelect") ?? "largest";
            int dockShips = (int)TerrainPlanner.Clamp(TerrainPlanner.Num(command, "dockShips", 0), 0, 4);
            long anchorId;
            bool byId = long.TryParse(Vault.Str(command, "anchorId"), NumberStyles.Integer, CultureInfo.InvariantCulture, out anchorId);

            // The anchor: the grid named by anchorId; with anchorSelect "connectors" the grid with
            // the most large connectors (Green Station's largest grid has none); else the largest grid.
            IMyCubeGrid anchor = null;
            int anchorScore = -1;
            foreach (List<IMyCubeGrid> group in Groups(GridLinkTypeEnum.Physical))
                foreach (IMyCubeGrid grid in group)
                {
                    int score;
                    if (byId) score = grid.EntityId == anchorId ? 1 : -1;
                    else if (anchorSelect == "connectors") score = grid.GridSizeEnum == MyCubeSize.Large ? ConnectorsOf(grid).Count : -1;
                    else score = ((MyCubeGrid)grid).BlocksCount;
                    if (score > anchorScore) { anchor = grid; anchorScore = score; }
                }

            if (anchor == null || anchorScore < 0) { Refuse(result, "no-anchor", byId ? "no grid with that id" : "the world has no grid"); yield break; }
            result["anchor"] = Id(anchor.EntityId);
            List<IMyCubeGrid> anchorPart = Group(anchor.EntityId, GridLinkTypeEnum.Mechanical);
            var anchorIds = new HashSet<long>();
            foreach (IMyCubeGrid grid in anchorPart) anchorIds.Add(grid.EntityId);

            long player = 0;
            var identities = new List<IMyIdentity>();
            MyAPIGateway.Players.GetAllIdentites(identities, null);
            foreach (IMyIdentity identity in identities) if (player == 0 && IsSteamIdentity(identity.IdentityId)) player = identity.IdentityId;
            result["playerIdentity"] = Id(player);
            if (player == 0) { Refuse(result, "no-player-identity", "the world has no identity with a Steam account"); yield break; }

            // 0. dockShips: no ship in the world starts docked. Move the smallest lone ships that
            // carry a connector with a large face in front of free anchor connectors and connect
            // them. Which face holds the port is tried both ways; the receipt says what worked.
            if (dockShips > 0)
            {
                var ships = new List<KeyValuePair<IMyCubeGrid, IMyShipConnector>>();
                foreach (List<IMyCubeGrid> group in Groups(GridLinkTypeEnum.Physical))
                {
                    if (group.Count != 1 || anchorIds.Contains(group[0].EntityId) || group[0].IsStatic) continue;
                    foreach (IMyShipConnector c in ConnectorsOf(group[0]))
                        if (LargeFace(c) && c.Status == Sandbox.ModAPI.Ingame.MyShipConnectorStatus.Unconnected) { ships.Add(new KeyValuePair<IMyCubeGrid, IMyShipConnector>(group[0], c)); break; }
                }

                ships.Sort(delegate (KeyValuePair<IMyCubeGrid, IMyShipConnector> a, KeyValuePair<IMyCubeGrid, IMyShipConnector> b) { return ((MyCubeGrid)a.Key).BlocksCount.CompareTo(((MyCubeGrid)b.Key).BlocksCount); });
                var ports = new List<IMyShipConnector>();
                foreach (IMyShipConnector c in ConnectorsOf(anchor))
                    if (LargeFace(c) && c.Status == Sandbox.ModAPI.Ingame.MyShipConnectorStatus.Unconnected) ports.Add(c);

                var placements = new List<object>();
                int next = 0;
                int attempts = 0;
                foreach (KeyValuePair<IMyCubeGrid, IMyShipConnector> ship in ships)
                {
                    if (placements.Count >= dockShips) break;
                    bool isDocked = false;
                    MatrixD home = ship.Key.WorldMatrix;
                    while (!isDocked && next < ports.Count)
                    {
                        IMyShipConnector port = ports[next++];
                        foreach (bool front in new[] { true, false })
                        {
                            if (isDocked || !Clear(anchor, port, front)) continue;
                            attempts++;
                            if (dockedOwner == "player") ship.Key.ChangeGridOwnership(player, MyOwnershipShareModeEnum.None);
                            PlaceAt(ship.Key, ship.Value, port, front);
                            ship.Value.Enabled = true;
                            port.Enabled = true;
                            for (int i = 0; i < 40 && ship.Value.Status != Sandbox.ModAPI.Ingame.MyShipConnectorStatus.Connectable; i++) yield return null;
                            if (ship.Value.Status != Sandbox.ModAPI.Ingame.MyShipConnectorStatus.Connectable) continue;
                            ship.Value.Connect();
                            for (int i = 0; i < 20 && ship.Value.Status != Sandbox.ModAPI.Ingame.MyShipConnectorStatus.Connected; i++) yield return null;
                            isDocked = ship.Value.Status == Sandbox.ModAPI.Ingame.MyShipConnectorStatus.Connected;
                            placements.Add(new Dictionary<string, object>
                            {
                                { "ship", Id(ship.Key.EntityId) }, { "shipName", ship.Key.DisplayName }, { "shipConnector", ship.Value.BlockDefinition.SubtypeName },
                                { "port", Id(port.EntityId) }, { "portFace", front ? "forward" : "backward" }, { "status", ship.Value.Status.ToString() },
                            });
                        }
                    }

                    if (!isDocked) { ship.Key.SetWorldMatrix(home); Still(ship.Key); }
                }

                result["dockPlacements"] = placements;
                result["dockShipCandidates"] = ships.Count;
                result["dockPorts"] = ports.Count;
                result["dockAttempts"] = attempts;
            }

            // 1. Connectors on the anchor's part.
            var connectors = new List<IMyShipConnector>();
            var slim = new List<IMySlimBlock>();
            foreach (IMyCubeGrid grid in anchorPart)
            {
                slim.Clear();
                grid.GetBlocks(slim, b => b.FatBlock is IMyShipConnector);
                foreach (IMySlimBlock block in slim) connectors.Add((IMyShipConnector)block.FatBlock);
            }

            var before = new Dictionary<string, object>();
            foreach (IMyShipConnector c in connectors)
            {
                string key = c.Status.ToString();
                object n;
                before[key] = (before.TryGetValue(key, out n) ? (int)n : 0) + 1;
            }

            result["connectors"] = connectors.Count;
            result["connectorStatusBefore"] = before;
            var docked = new HashSet<long>();
            if (connect == "disconnect")
            {
                foreach (IMyShipConnector c in connectors)
                {
                    if (c.Status != Sandbox.ModAPI.Ingame.MyShipConnectorStatus.Connected) continue;
                    if (c.OtherConnector != null && !anchorIds.Contains(c.OtherConnector.CubeGrid.EntityId)) docked.Add(c.OtherConnector.CubeGrid.EntityId);
                    c.Disconnect();
                }
            }
            else if (connect == "connect")
            {
                foreach (IMyShipConnector c in connectors)
                {
                    if (c.Status == Sandbox.ModAPI.Ingame.MyShipConnectorStatus.Connectable) c.Connect();
                }
            }

            for (int i = 0; i < 60; i++) yield return null;
            if (connect != "disconnect")
            {
                foreach (IMyShipConnector c in connectors)
                {
                    if (c.Status != Sandbox.ModAPI.Ingame.MyShipConnectorStatus.Connected || c.OtherConnector == null) continue;
                    long other = c.OtherConnector.CubeGrid.EntityId;
                    if (!anchorIds.Contains(other)) docked.Add(other);
                }
            }

            var after = new Dictionary<string, object>();
            foreach (IMyShipConnector c in connectors)
            {
                string key = c.Status.ToString();
                object n;
                after[key] = (after.TryGetValue(key, out n) ? (int)n : 0) + 1;
            }

            result["connectorStatusAfter"] = after;

            // The anchor (with what is docked) to an NPC faction, as economy-setup does for K4.
            if (anchorOwner == "npc")
            {
                IMyFaction npc = null;
                foreach (IMyFaction faction in factions.Factions.Values)
                {
                    if (npc != null || faction == null || IsSteamIdentity(faction.FounderId) || !faction.IsEveryoneNpc()) continue;
                    if (string.Equals(faction.Tag, "SPRT", StringComparison.OrdinalIgnoreCase)) continue;
                    npc = faction;
                }

                if (npc == null) { Refuse(result, "no-npc-faction", "no NPC faction"); yield break; }
                // Friendly first, as a trade station is to the players who dock there: with the
                // default relation the connectors let go of the player's ships when the owner
                // changes, and they drift into the station (exempt02 to exempt05). The order that keeps
                // them docked is K4's (capall02): the whole docked group goes to the NPC, then the ships
                // go back to the player (step 2). A player ship never locks onto an NPC-owned port here.
                factions.SetReputationBetweenPlayerAndFaction(player, npc.FactionId, 1500);
                IMyFaction playerFaction = factions.TryGetPlayerFaction(player);
                if (playerFaction != null)
                {
                    factions.SetReputation(npc.FactionId, playerFaction.FactionId, 1500);
                    factions.SetReputation(playerFaction.FactionId, npc.FactionId, 1500);
                }

                result["npcReputationSet"] = 1500;
                List<IMyCubeGrid> dockedGroup = Group(anchor.EntityId, GridLinkTypeEnum.Physical) ?? anchorPart;
                foreach (IMyCubeGrid grid in dockedGroup) if (!anchorIds.Contains(grid.EntityId)) grid.ChangeGridOwnership(npc.FounderId, MyOwnershipShareModeEnum.Faction);
                for (int i = 0; i < 10; i++) yield return null;
                foreach (IMyCubeGrid grid in anchorPart)
                {
                    // Shared with all, as an NPC trade station's connectors are: with faction sharing
                    // the connectors let go of the player's ships (exempt02: one drifted and broke).
                    grid.ChangeGridOwnership(npc.FounderId, MyOwnershipShareModeEnum.All);
                    var npcSlim = new List<IMySlimBlock>();
                    grid.GetBlocks(npcSlim, null);
                    foreach (IMySlimBlock block in npcSlim) ((Sandbox.Game.Entities.Cube.MySlimBlock)block).TransferAuthorship(npc.FounderId);
                }

                result["npcTag"] = npc.Tag;
                result["npcFounder"] = Id(npc.FounderId);
            }


            // 2. Docked ships (their own mechanical parts) to the player.
            var dockedGrids = new List<object>();
            var dockedParts = new List<object>();
            var seen = new HashSet<long>();
            foreach (long id in docked)
            {
                List<IMyCubeGrid> part = Group(id, GridLinkTypeEnum.Mechanical);
                if (part == null) continue;
                var ids = new List<object>();
                foreach (IMyCubeGrid grid in part)
                {
                    if (anchorIds.Contains(grid.EntityId) || !seen.Add(grid.EntityId)) continue;
                    ids.Add(Id(grid.EntityId));
                    dockedGrids.Add(Id(grid.EntityId));
                    if (dockedOwner == "player") grid.ChangeGridOwnership(player, MyOwnershipShareModeEnum.None);
                }

                if (ids.Count > 0) dockedParts.Add(ids);
            }

            result["dockedGridIds"] = dockedGrids;
            result["dockedParts"] = dockedParts;

            // 3. The anchor's part to an NPC faction or the player; its name.
            if (anchorOwner == "player")
            {
                foreach (IMyCubeGrid grid in anchorPart) grid.ChangeGridOwnership(player, MyOwnershipShareModeEnum.None);
            }

            // An owner change can release a connector: connect again what was docked.
            if (connect != "disconnect" && anchorOwner != "keep")
            {
                int relocked = 0;
                for (int i = 0; i < 10; i++) yield return null;
                foreach (IMyShipConnector c in connectors)
                    if (c.Status == Sandbox.ModAPI.Ingame.MyShipConnectorStatus.Connectable) { c.Connect(); relocked++; }
                for (int i = 0; i < 30; i++) yield return null;
                result["relockedAfterOwnerChange"] = relocked;
            }

            if (!string.IsNullOrEmpty(anchorName)) anchor.CustomName = anchorName;
            result["anchorName"] = anchor.DisplayName;

            // 4. The smallest other groups to the player; the first one renamed.
            var others = new List<List<IMyCubeGrid>>();
            foreach (List<IMyCubeGrid> group in Groups(GridLinkTypeEnum.Physical))
            {
                bool skip = false;
                foreach (IMyCubeGrid grid in group) skip |= anchorIds.Contains(grid.EntityId) || seen.Contains(grid.EntityId);
                if (!skip) others.Add(group);
            }

            others.Sort(delegate (List<IMyCubeGrid> a, List<IMyCubeGrid> b) { return GroupBlocks(a).CompareTo(GroupBlocks(b)); });
            var playerGrids = new List<object>();
            for (int k = 0; k < givePlayers && k < others.Count; k++)
            {
                foreach (IMyCubeGrid grid in others[k]) grid.ChangeGridOwnership(player, MyOwnershipShareModeEnum.None);
                if (k == 0 && !string.IsNullOrEmpty(playerGridName)) others[k][0].CustomName = playerGridName;
                playerGrids.Add(new Dictionary<string, object>
                {
                    { "gridId", Id(others[k][0].EntityId) }, { "subjectId", SubjectId(others[k]) }, { "name", others[k][0].DisplayName },
                });
            }

            result["playerGrids"] = playerGrids;

            // 5. The player's faction.
            if (!string.IsNullOrEmpty(playerTag))
            {
                IMyFaction mine = factions.TryGetPlayerFaction(player);
                if (mine == null)
                {
                    factions.CreateFaction(player, playerTag, "Heimdall lab players", string.Empty, string.Empty);
                    for (int i = 0; i < 30 && factions.TryGetPlayerFaction(player) == null; i++) yield return null;
                    mine = factions.TryGetPlayerFaction(player);
                }

                result["playerFactionTag"] = mine == null ? null : mine.Tag;
                result["playerFactionIsNpc"] = mine == null ? (object)null : mine.IsEveryoneNpc();
            }

            for (int i = 0; i < 30; i++) yield return null;
            var statusEnd = new Dictionary<string, object>();
            foreach (IMyShipConnector c in connectors)
            {
                string key = c.Status.ToString();
                object n;
                statusEnd[key] = (statusEnd.TryGetValue(key, out n) ? (int)n : 0) + 1;
            }

            result["connectorStatusEnd"] = statusEnd;
            var physical = new List<object>();
            List<IMyCubeGrid> whole = Group(anchor.EntityId, GridLinkTypeEnum.Physical);
            if (whole != null) foreach (IMyCubeGrid grid in whole) physical.Add(Id(grid.EntityId));
            result["anchorPhysicalGridIds"] = physical;
            result["anchorPartGridIds"] = new List<object>(ToIds(anchorPart));
            result["anchorSubjectId"] = SubjectId(anchorPart);
            result["outcome"] = "ok";
        }

        private static List<IMyShipConnector> ConnectorsOf(IMyCubeGrid grid)
        {
            var list = new List<IMyShipConnector>();
            var slim = new List<IMySlimBlock>();
            grid.GetBlocks(slim, b => b.FatBlock is IMyShipConnector);
            foreach (IMySlimBlock block in slim) list.Add((IMyShipConnector)block.FatBlock);
            return list;
        }

        // A large-grid connector or a small-grid "ConnectorMedium": the faces that mate.
        private static bool LargeFace(IMyShipConnector c)
        {
            string subtype = c.BlockDefinition.SubtypeName ?? string.Empty;
            return c.CubeGrid.GridSizeEnum == MyCubeSize.Large ? subtype == "Connector" : subtype == "ConnectorMedium";
        }

        // Nothing of the grid's own in the six cells in front of the chosen face.
        private static bool Clear(IMyCubeGrid grid, IMyShipConnector c, bool front)
        {
            Base6Directions.Direction face = front ? c.Orientation.Forward : Base6Directions.GetOppositeDirection(c.Orientation.Forward);
            Vector3I dir = Base6Directions.GetIntVector(face);
            for (int k = 1; k <= 6; k++)
            {
                IMySlimBlock block = grid.GetCubeBlock(c.Position + dir * k);
                if (block != null && block.FatBlock != c) return false;
            }

            return true;
        }

        private static double HalfDepth(IMyShipConnector c)
        {
            double z = Math.Abs(((IMyEntity)c).LocalAABB.HalfExtents.Z);
            return z > 0.01 ? z : c.CubeGrid.GridSize * 0.5;
        }

        // The ship's connector face to face with the port, its face on the port's chosen side.
        private static void PlaceAt(IMyCubeGrid ship, IMyShipConnector shipConnector, IMyShipConnector port, bool front)
        {
            MatrixD a = port.WorldMatrix;
            Vector3D outward = front ? a.Forward : a.Backward;
            Vector3D position = a.Translation + outward * (HalfDepth(port) + HalfDepth(shipConnector) + 0.05);
            Vector3D shipForward = front ? -outward : outward;
            MatrixD target = MatrixD.CreateWorld(position, shipForward, a.Up);
            MatrixD local = shipConnector.WorldMatrix * MatrixD.Invert(ship.WorldMatrix);
            ship.SetWorldMatrix(MatrixD.Invert(local) * target);
            Still(ship);
        }

        private static void Still(IMyCubeGrid grid)
        {
            if (grid.Physics == null) return;
            grid.Physics.LinearVelocity = Vector3.Zero;
            grid.Physics.AngularVelocity = Vector3.Zero;
        }

        private static IEnumerable<object> ToIds(List<IMyCubeGrid> grids)
        {
            foreach (IMyCubeGrid grid in grids) yield return Id(grid.EntityId);
        }
    }
}
