using System;
using System.Collections;
using System.Collections.Generic;
using System.Collections.ObjectModel;
using Heimdall.Sdk.Wire;

namespace Heimdall.Sdk
{
    /// <summary>One sector of the cluster, from the Controller's atlas.</summary>
    public sealed class SectorInfo
    {
        public string Id { get; internal set; }
        public string Name { get; internal set; }

        /// <summary>The atlas role, for example <c>root</c> or <c>child</c>.</summary>
        public string Role { get; internal set; }

        /// <summary>The node (server) that hosts the sector.</summary>
        public string Node { get; internal set; }
    }

    /// <summary>A player online on this server, or (in <see cref="ClusterSnapshot.ClusterPlayers"/>) anywhere in the cluster.</summary>
    public sealed class PlayerInfo
    {
        public ulong SteamId { get; internal set; }

        /// <summary>This server's identity ID; 0 for a player on another node.</summary>
        public long IdentityId { get; internal set; }

        public string Name { get; internal set; }

        /// <summary>The node (server) the player is on.</summary>
        public string Node { get; internal set; }

        /// <summary>The player's faction tag on their node, or empty.</summary>
        public string FactionTag { get; internal set; }

        /// <summary>When the player joined their node, Unix milliseconds (0 = unknown).</summary>
        public long JoinedUnixMs { get; internal set; }
    }

    /// <summary>
    /// What this server knows about the cluster, as of <see cref="AtUnixMs"/>.
    /// Reading it costs no I/O: the host refreshes it from its worker thread
    /// (the Controller's atlas about once a minute, local players every few
    /// seconds) and swaps the whole snapshot.
    /// </summary>
    public sealed class ClusterSnapshot
    {
        private static readonly ReadOnlyCollection<SectorInfo> NoSectors = new ReadOnlyCollection<SectorInfo>(new SectorInfo[0]);
        private static readonly ReadOnlyCollection<PlayerInfo> NoPlayers = new ReadOnlyCollection<PlayerInfo>(new PlayerInfo[0]);

        internal ClusterSnapshot()
        {
            Node = string.Empty;
            Controller = "no-host";
            Presence = "unavailable";
            Sectors = NoSectors;
            LocalPlayers = NoPlayers;
            ClusterPlayers = NoPlayers;
        }

        /// <summary>This server's node ID (empty without a bridge credential).</summary>
        public string Node { get; internal set; }

        /// <summary>When the host built the snapshot, Unix milliseconds.</summary>
        public long AtUnixMs { get; internal set; }

        /// <summary><c>reachable</c>, <c>unreachable</c>, <c>no-bridge</c>, or <c>no-host</c> when Commands is not loaded.</summary>
        public string Controller { get; internal set; }

        /// <summary>When the sectors were last read from the Controller, Unix milliseconds (0 = never).</summary>
        public long SectorsAtUnixMs { get; internal set; }

        public IList<SectorInfo> Sectors { get; internal set; }

        /// <summary>The sectors this node hosts.</summary>
        public IList<SectorInfo> LocalSectors
        {
            get
            {
                var mine = new List<SectorInfo>();
                foreach (var sector in Sectors)
                {
                    if (sector.Node == Node)
                    {
                        mine.Add(sector);
                    }
                }

                return mine.AsReadOnly();
            }
        }

        /// <summary>Players online on this server.</summary>
        public IList<PlayerInfo> LocalPlayers { get; internal set; }

        /// <summary>
        /// <c>cluster</c> when <see cref="ClusterPlayers"/> holds the
        /// Controller's cluster-wide list (L5 slice E, refreshed about every
        /// 15 s); <c>local-only</c> when the Controller's list is not available,
        /// so only <see cref="LocalPlayers"/> is known.
        /// </summary>
        public string Presence { get; internal set; }

        /// <summary>Players online on every node that reported recently (empty unless <see cref="Presence"/> is <c>cluster</c>).</summary>
        public IList<PlayerInfo> ClusterPlayers { get; internal set; }

        /// <summary>When the cluster list was read from the Controller, Unix milliseconds (0 = never).</summary>
        public long PresenceAtUnixMs { get; internal set; }

        /// <summary>Online anywhere in the cluster (or on this server when presence is <c>local-only</c>).</summary>
        public bool IsOnline(ulong steamId)
        {
            return IsOnlineHere(steamId) || Find(ClusterPlayers, steamId) != null;
        }

        /// <summary>Online on this server.</summary>
        public bool IsOnlineHere(ulong steamId)
        {
            return Find(LocalPlayers, steamId) != null;
        }

        /// <summary>The node a player is on, or null when not online anywhere known.</summary>
        public string NodeOf(ulong steamId)
        {
            if (IsOnlineHere(steamId))
            {
                return Node;
            }

            var found = Find(ClusterPlayers, steamId);
            return found != null ? found.Node : null;
        }

        private static PlayerInfo Find(IList<PlayerInfo> players, ulong steamId)
        {
            foreach (var player in players)
            {
                if (player.SteamId == steamId)
                {
                    return player;
                }
            }

            return null;
        }
    }

    public static class HeimdallCluster
    {
        /// <summary>The newest snapshot; never null (an empty one without a host).</summary>
        public static ClusterSnapshot Current
        {
            get { return From(AppDomain.CurrentDomain.GetData(SdkWire.ClusterSlot) as IDictionary<string, object>); }
        }

        internal static ClusterSnapshot From(IDictionary<string, object> data)
        {
            var snapshot = new ClusterSnapshot();
            if (data == null || SdkWire.Text(data, "schema") != SdkWire.ClusterSchema)
            {
                return snapshot;
            }

            snapshot.Node = SdkWire.Text(data, "node");
            snapshot.AtUnixMs = SdkWire.Number(data, "atUnixMs");
            snapshot.Controller = SdkWire.Text(data, "controller");
            snapshot.SectorsAtUnixMs = SdkWire.Number(data, "sectorsAtUnixMs");
            snapshot.Presence = SdkWire.Text(data, "presence");
            var sectors = new List<SectorInfo>();
            foreach (var item in Items(data, "sectors"))
            {
                sectors.Add(new SectorInfo
                {
                    Id = SdkWire.Text(item, "id"),
                    Name = SdkWire.Text(item, "name"),
                    Role = SdkWire.Text(item, "role"),
                    Node = SdkWire.Text(item, "node")
                });
            }

            snapshot.Sectors = sectors.AsReadOnly();
            snapshot.LocalPlayers = Players(data, "localPlayers", snapshot.Node);
            snapshot.ClusterPlayers = Players(data, "clusterPlayers", string.Empty);
            snapshot.PresenceAtUnixMs = SdkWire.Number(data, "presenceAtUnixMs");
            return snapshot;
        }

        private static ReadOnlyCollection<PlayerInfo> Players(IDictionary<string, object> data, string key, string defaultNode)
        {
            var players = new List<PlayerInfo>();
            foreach (var item in Items(data, key))
            {
                var node = SdkWire.Text(item, "node");
                players.Add(new PlayerInfo
                {
                    SteamId = (ulong)SdkWire.Number(item, "steamId"),
                    IdentityId = SdkWire.Number(item, "identityId"),
                    Name = SdkWire.Text(item, "name"),
                    Node = node.Length > 0 ? node : defaultNode,
                    FactionTag = SdkWire.Text(item, "factionTag"),
                    JoinedUnixMs = SdkWire.Number(item, "joinedUnixMs")
                });
            }

            return players.AsReadOnly();
        }

        private static IEnumerable<IDictionary<string, object>> Items(IDictionary<string, object> data, string key)
        {
            object value;
            if (!data.TryGetValue(key, out value) || !(value is IEnumerable))
            {
                yield break;
            }

            foreach (var item in (IEnumerable)value)
            {
                var entry = item as IDictionary<string, object>;
                if (entry != null)
                {
                    yield return entry;
                }
            }
        }
    }
}
