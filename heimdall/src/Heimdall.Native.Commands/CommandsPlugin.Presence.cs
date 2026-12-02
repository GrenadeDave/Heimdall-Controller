using System;
using System.Collections.Generic;
using System.Globalization;
using Sandbox.Game.World;
using Sandbox.ModAPI;
using VRage.Game.ModAPI;
using VRage.GameServices;

namespace Heimdall.Native.Commands
{
    /// <summary>
    /// L5 slice E on the game thread: this node's online players for the
    /// Controller's cluster presence. Only memory work happens here; the
    /// worker posts the list (<c>POST /v1/presence</c>) and reads the
    /// cluster-wide one back for the SDK.
    /// </summary>
    public sealed partial class CommandsPlugin
    {
        private const int PresenceRefreshMilliseconds = 15000;
        private const int MaxPresencePlayers = 512;
        private readonly Dictionary<ulong, long> _joinedAt = new Dictionary<ulong, long>();
        // Lab only (HEIMDALL_COMMANDS_LAB_INJECT): scripted joins, since an injected
        // player has no network connection and is never in GetOnlinePlayers.
        private readonly Dictionary<ulong, string> _labPlayers = new Dictionary<ulong, string>();
        private string _presenceReason = "start";
        private long _lastPresenceMs = long.MinValue;

        private void OnClientLeft(ulong steamId, MyChatMemberStateChangeEnum state)
        {
            _worker.Report("client-left", "steamId", steamId.ToString(CultureInfo.InvariantCulture), "state", state.ToString());
            _sdk.Publish("player.left", "steamId", steamId.ToString(CultureInfo.InvariantCulture));
            lock (_inboxGate)
            {
                _joinedAt.Remove(steamId);
                _labPlayers.Remove(steamId);
                _presenceReason = "leave";
            }
        }

        /// <summary>Join bookkeeping (called from <c>OnClientJoined</c>, any thread).</summary>
        private void NotePresenceJoin(ulong steamId, string labName)
        {
            lock (_inboxGate)
            {
                if (!_joinedAt.ContainsKey(steamId))
                {
                    _joinedAt[steamId] = NowMs();
                }

                if (labName != null && _labPlayers.Count < MaxPresencePlayers)
                {
                    _labPlayers[steamId] = labName;
                }

                _presenceReason = "join";
            }
        }

        private void PresenceTick()
        {
            var now = NowMs();
            string reason;
            lock (_inboxGate)
            {
                reason = _presenceReason;
                _presenceReason = null;
            }

            if (reason == null && _lastPresenceMs != long.MinValue && now - _lastPresenceMs < PresenceRefreshMilliseconds)
            {
                return;
            }

            _lastPresenceMs = now;
            var players = new List<object>();
            var seen = new HashSet<ulong>();
            foreach (var player in MySession.Static.Players.GetOnlinePlayers())
            {
                var steam = player.Id.SteamId;
                if (steam == 0 || player.Id.SerialId != 0 || players.Count >= MaxPresencePlayers || !seen.Add(steam))
                {
                    continue;
                }

                players.Add(PresenceEntry(steam, player.DisplayName, player.Identity != null ? player.Identity.IdentityId : 0L, now));
            }

            lock (_inboxGate)
            {
                foreach (var lab in _labPlayers)
                {
                    if (players.Count < MaxPresencePlayers && seen.Add(lab.Key))
                    {
                        players.Add(PresenceEntry(lab.Key, lab.Value, 0L, now));
                    }
                }
            }

            _worker.SetPresence(CommandWorker.PresenceBody(reason ?? "refresh", players));
        }

        private Dictionary<string, object> PresenceEntry(ulong steam, string name, long identityId, long now)
        {
            long joined;
            lock (_inboxGate)
            {
                if (!_joinedAt.TryGetValue(steam, out joined))
                {
                    // Online before the plugin saw a join (for example after a
                    // plugin reload): first seen now.
                    joined = now;
                    _joinedAt[steam] = joined;
                }
            }

            var tag = string.Empty;
            if (identityId != 0 && MyAPIGateway.Session != null && MyAPIGateway.Session.Factions != null)
            {
                IMyFaction faction = MyAPIGateway.Session.Factions.TryGetPlayerFaction(identityId);
                tag = faction != null ? faction.Tag ?? string.Empty : string.Empty;
            }

            var entry = new Dictionary<string, object>();
            entry["steamId"] = steam.ToString(CultureInfo.InvariantCulture);
            entry["name"] = name ?? string.Empty;
            entry["factionTag"] = tag;
            entry["joinedUnixMs"] = joined;
            return entry;
        }
    }
}
