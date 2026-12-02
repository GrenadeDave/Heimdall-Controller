using System;
using System.Collections;
using System.Collections.Generic;
using System.Globalization;
using System.Reflection;
using Sandbox.Game.Entities;
using Sandbox.ModAPI;
using VRage.Game;
using VRage.Game.Entity;
using VRage.Game.ModAPI;
using VRageMath;

namespace Heimdall.Native.Backup
{
    /// <summary>
    /// L2-24 lab op (live proof only): an economy trade station on a dedicated server with no
    /// players, one grid group owned by an NPC and two owned by a player.
    ///
    /// Keen spawns a station's grid only when its procedural cell is generated around a
    /// tracked entity (normally a player). This op moves one not-yet-spawned station of an
    /// NPC faction next to an anchor grid (MyFactionStation.SetPosition), tracks the anchor
    /// (MyProceduralWorldGenerator.TrackEntity) and waits until the faction's station
    /// record has a StationEntityId whose grid exists. If Keen doesn't spawn it (it only does
    /// near a real player), the faction's own station record is bound to the anchor grid,
    /// owned by the faction's founder. Nothing here runs outside the lab command file.
    /// </summary>
    internal sealed partial class BackupRunner
    {
        private IEnumerator EconomySetup(Dictionary<string, object> command, Dictionary<string, object> result)
        {
            double offset = TerrainPlanner.Num(command, "offsetM", 4000);
            double radius = TerrainPlanner.Num(command, "radiusM", 25000);
            int waitFrames = (int)TerrainPlanner.Clamp(TerrainPlanner.Num(command, "waitFrames", 1200), 0, 36000);
            IMyFactionCollection factions = MyAPIGateway.Session.Factions;

            // An NPC faction's station that has no grid yet (its founder has no Steam account).
            IMyFaction stationFaction = null;
            IMyFactionStation station = null;
            int total = 0;
            foreach (IMyFaction faction in factions.Factions.Values)
            {
                if (faction == null || IsSteamIdentity(faction.FounderId)) continue;
                // Not the pirates: their station's turrets shoot the player grids next to it (eco02).
                bool hostile = string.Equals(faction.Tag, "SPRT", StringComparison.OrdinalIgnoreCase);
                foreach (IMyFactionStation candidate in faction.Stations)
                {
                    total++;
                    if (station == null && !hostile && candidate.StationEntityId == 0)
                    {
                        station = candidate;
                        stationFaction = faction;
                    }
                }
            }

            result["stationsInWorld"] = total;
            if (station == null) { Refuse(result, "no-station", "no unspawned NPC faction station in this world"); yield break; }
            result["stationFaction"] = stationFaction.Tag;
            result["stationFounder"] = Id(stationFaction.FounderId);
            result["stationOriginalPosition"] = Vec(station.Position);

            // Anchor (and the station's grid if Keen won't spawn one): the grid named by anchorId
            // (L2-28: the grid-lab docking grid), else the largest group's largest grid.
            List<List<IMyCubeGrid>> groups = Groups(GridLinkTypeEnum.Physical);
            IMyCubeGrid anchor = null;
            int anchorBlocks = -1;
            long anchorId;
            if (long.TryParse(Vault.Str(command, "anchorId"), NumberStyles.Integer, CultureInfo.InvariantCulture, out anchorId))
            {
                foreach (List<IMyCubeGrid> group in groups)
                    foreach (IMyCubeGrid grid in group)
                        if (grid.EntityId == anchorId) anchor = grid;
            }
            else
            {
                foreach (List<IMyCubeGrid> group in groups)
                    foreach (IMyCubeGrid grid in group)
                    {
                        int blocks = ((MyCubeGrid)grid).BlocksCount;
                        if (blocks > anchorBlocks) { anchor = grid; anchorBlocks = blocks; }
                    }
            }

            if (anchor == null) { Refuse(result, "no-anchor", "the world has no grid to anchor the station to"); yield break; }
            result["anchor"] = Id(anchor.EntityId);
            Vector3D target = anchor.WorldMatrix.Translation + new Vector3D(offset, 0, 0);
            result["stationPosition"] = Vec(target);

            // 1. Ask Keen to spawn it: move the station next to the anchor and track the anchor.
            Assembly game = typeof(MyCubeGrid).Assembly;
            MethodInfo setPosition = station.GetType().GetMethod("SetPosition", BindingFlags.Public | BindingFlags.NonPublic | BindingFlags.Instance, null, new[] { typeof(Vector3D) }, null);
            Type generatorType = game.GetType("Sandbox.Game.World.Generator.MyProceduralWorldGenerator");
            object generator = generatorType == null ? null : StaticOf(generatorType);
            MethodInfo track = generatorType == null ? null : generatorType.GetMethod("TrackEntity", BindingFlags.Public | BindingFlags.NonPublic | BindingFlags.Instance, null, new[] { typeof(MyEntity), typeof(double) }, null);
            result["proceduralGenerator"] = generator != null;
            int frames = 0;
            if (setPosition != null && generator != null && track != null)
            {
                setPosition.Invoke(station, new object[] { target });
                track.Invoke(generator, new object[] { (MyEntity)anchor, radius });
                while (frames < waitFrames)
                {
                    long id = station.StationEntityId;
                    if (id != 0 && Exists(id)) break;
                    frames++;
                    yield return null;
                }
            }

            result["framesWaited"] = frames;
            bool spawned = station.StationEntityId != 0 && Exists(station.StationEntityId);
            result["spawnedByKeen"] = spawned;

            // 2. Keen only spawns station grids near a real player (none on a lab server). Then bind
            // the faction's own station record to the anchor grid (StationEntityId), owned by the
            // faction's founder, as Keen does for a spawned station. The plugin reads exactly this.
            List<List<IMyCubeGrid>> all = Groups(GridLinkTypeEnum.Physical);
            List<IMyCubeGrid> stationGroup = null;
            if (!spawned)
            {
                PropertyInfo idProperty = station.GetType().GetProperty("StationEntityId", BindingFlags.Public | BindingFlags.NonPublic | BindingFlags.Instance);
                MethodInfo setId = idProperty == null ? null : idProperty.GetSetMethod(true);
                if (setId == null) { Refuse(result, "engine-changed", "MyFactionStation.StationEntityId has no setter"); yield break; }
                setId.Invoke(station, new object[] { anchor.EntityId });
                foreach (List<IMyCubeGrid> group in all) if (group.Contains(anchor)) stationGroup = group;
                foreach (IMyCubeGrid grid in stationGroup) grid.ChangeGridOwnership(stationFaction.FounderId, MyOwnershipShareModeEnum.Faction);
                result["stationBoundToLabGrid"] = true;
            }
            else
            {
                foreach (List<IMyCubeGrid> group in all) foreach (IMyCubeGrid grid in group) if (grid.EntityId == station.StationEntityId) stationGroup = group;
                result["stationBoundToLabGrid"] = false;
            }

            for (int i = 0; i < 30; i++) yield return null;
            result["stationEntityId"] = Id(station.StationEntityId);
            result["stationSpawned"] = station.StationEntityId != 0 && Exists(station.StationEntityId);
            if (stationGroup == null) { Refuse(result, "station-group-missing", "no group holds the station grid"); yield break; }

            // 3. The other groups, smallest first: one goes to the NPC faction, the next two to a
            // player (an identity with a Steam account). The rest stay as they are.
            long player = 0;
            var identities = new List<IMyIdentity>();
            MyAPIGateway.Players.GetAllIdentites(identities, null);
            foreach (IMyIdentity identity in identities) if (player == 0 && IsSteamIdentity(identity.IdentityId)) player = identity.IdentityId;
            result["playerIdentity"] = Id(player);
            if (player == 0) { Refuse(result, "no-player-identity", "the world has no identity with a Steam account"); yield break; }
            var others = new List<List<IMyCubeGrid>>();
            foreach (List<IMyCubeGrid> group in all) if (!ReferenceEquals(group, stationGroup) && !group.Contains(anchor)) others.Add(group);
            others.Sort(delegate (List<IMyCubeGrid> a, List<IMyCubeGrid> b) { return GroupBlocks(a).CompareTo(GroupBlocks(b)); });
            if (others.Count < 3) { Refuse(result, "too-few-groups", "need three groups besides the station"); yield break; }
            // Like an NPC-spawned grid: owned AND built by the NPC (L9-10 #2: a block a player built
            // makes a grid a player's, so a player-built grid handed to an NPC stays archived).
            var npcBlocks = new List<IMySlimBlock>();
            foreach (IMyCubeGrid grid in others[0])
            {
                grid.ChangeGridOwnership(stationFaction.FounderId, MyOwnershipShareModeEnum.Faction);
                npcBlocks.Clear();
                grid.GetBlocks(npcBlocks, null);
                foreach (IMySlimBlock block in npcBlocks) ((Sandbox.Game.Entities.Cube.MySlimBlock)block).TransferAuthorship(stationFaction.FounderId);
            }
            var players = new List<object>();
            for (int k = 1; k <= 2; k++)
            {
                foreach (IMyCubeGrid grid in others[k]) grid.ChangeGridOwnership(player, MyOwnershipShareModeEnum.None);
                players.Add(SubjectId(others[k]));
            }

            for (int i = 0; i < 30; i++) yield return null;
            result["stationSubjectId"] = SubjectId(stationGroup);
            result["npcSubjectId"] = SubjectId(others[0]);
            result["npcRoot"] = Id(others[0][0].EntityId);
            result["npcBlocks"] = GroupBlocks(others[0]);
            result["npcOwnerIsPlayer"] = IsPlayerGroup(others[0]);
            result["playerSubjectIds"] = players;
            result["outcome"] = "ok";
        }

        private static long GroupBlocks(List<IMyCubeGrid> group)
        {
            long blocks = 0;
            foreach (IMyCubeGrid grid in group) blocks += ((MyCubeGrid)grid).BlocksCount;
            return blocks;
        }

        private static object StaticOf(Type type)
        {
            const BindingFlags flags = BindingFlags.Public | BindingFlags.NonPublic | BindingFlags.Static;
            PropertyInfo property = type.GetProperty("Static", flags);
            if (property != null) return property.GetValue(null, null);
            FieldInfo field = type.GetField("Static", flags);
            return field == null ? null : field.GetValue(null);
        }

        private static object[] Vec(Vector3D v)
        {
            return new object[] { v.X, v.Y, v.Z };
        }
    }
}
