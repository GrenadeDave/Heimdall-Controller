using System;
using System.Collections;
using System.Reflection;
using Sandbox.Game.World;

namespace Heimdall.Native.Destination
{
    /// <summary>
    /// Lab only (HEIMDALL_LAB_STEAM_OWNER): bind a Steam ID to an identity in
    /// this world, as a joining player would, so cross-world owner mapping can
    /// be exercised without a game client. Each world creates its own identity
    /// for the same Steam ID, which is exactly the remap case. Game thread.
    /// Production code never calls this; slice F's player transfer replaces it.
    /// </summary>
    public static class LabIdentity
    {
        public static long Bind(ulong steamId, string name, out string detail)
        {
            detail = string.Empty;
            var players = MySession.Static == null ? null : MySession.Static.Players;
            if (players == null || steamId == 0)
            {
                detail = "no-session";
                return 0;
            }

            var existing = players.TryGetIdentityId(steamId, 0);
            if (existing != 0)
            {
                detail = "existing";
                return existing;
            }

            var identity = players.CreateNewIdentity(name, null, null, false, false);
            detail = Map(players, steamId, identity.IdentityId);
            return identity.IdentityId;
        }

        /// <summary>
        /// L1-22: after a restart, bind the Steam ID to the identity recorded for
        /// a parked character again. Keen saves the binding only for players it
        /// knows, so a Steam ID bound by <see cref="Bind"/> comes back unbound;
        /// without this a later bind would create a second identity. If the
        /// Steam ID is already bound, that identity is returned unchanged.
        /// </summary>
        public static long Rebind(ulong steamId, long identityId, out string detail)
        {
            detail = string.Empty;
            var players = MySession.Static == null ? null : MySession.Static.Players;
            if (players == null || steamId == 0)
            {
                detail = "no-session";
                return 0;
            }

            var existing = players.TryGetIdentityId(steamId, 0);
            if (existing != 0)
            {
                detail = existing == identityId ? "existing" : "existing-other";
                return existing;
            }

            if (identityId == 0 || players.TryGetIdentity(identityId) == null)
            {
                detail = "identity-missing";
                return 0;
            }

            detail = Map(players, steamId, identityId);
            return identityId;
        }

        private static string Map(Sandbox.Game.Multiplayer.MyPlayerCollection players, ulong steamId, long identityId)
        {
            var playerId = new MyPlayer.PlayerId(steamId, 0);
            var flags = BindingFlags.Instance | BindingFlags.NonPublic;
            var forward = players.GetType().GetField("m_playerIdentityIds", flags);
            var backward = players.GetType().GetField("m_identityPlayerIds", flags);
            var forwardMap = forward == null ? null : forward.GetValue(players) as IDictionary;
            var backwardMap = backward == null ? null : backward.GetValue(players) as IDictionary;
            if (forwardMap == null || backwardMap == null)
            {
                return "player-maps-unresolved";
            }

            forwardMap[playerId] = identityId;
            backwardMap[identityId] = playerId;
            return players.TryGetSteamId(identityId) == steamId ? "bound" : "bind-not-visible";
        }
    }
}
