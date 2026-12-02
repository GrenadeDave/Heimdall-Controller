using System;
using System.Collections;
using System.Collections.Generic;
using System.Globalization;
using Sandbox.ModAPI;
using VRage.Game;
using VRage.Game.ModAPI;
using VRage.ModAPI;

namespace Heimdall.Native.Backup
{
    /// <summary>
    /// Lab-only helpers for the owner-run Steam client test (scenario "client").
    /// They change ownership and faction membership, so they run only on a
    /// disposable copied world and only when the command file asks for them.
    ///
    ///   await-player   wait for a non-bot player with a character; remembers it as "player"
    ///   say            server chat line (instructions for the person at the client)
    ///   set-owner      give a grid group to the remembered player (lab mutation)
    ///   join-faction   add the remembered player to a faction by tag (lab mutation)
    ///   await-occupied wait until someone is seated in the given grid group
    /// </summary>
    internal sealed partial class BackupRunner
    {
        private IMyPlayer _player;

        private IEnumerator AwaitPlayer(Dictionary<string, object> command, Dictionary<string, object> result)
        {
            int limit;
            if (!int.TryParse(Vault.Str(command, "timeoutFrames") ?? "36000", out limit)) limit = 36000;
            int frames = 0;
            while (frames < limit)
            {
                var players = new List<IMyPlayer>();
                MyAPIGateway.Players.GetPlayers(players, p => !p.IsBot && p.Character != null);
                if (players.Count > 0)
                {
                    _player = players[0];
                    result["playerIdentityId"] = Id(_player.IdentityId);
                    result["playerSteamId"] = _player.SteamUserId.ToString(CultureInfo.InvariantCulture);
                    result["playerName"] = _player.DisplayName;
                    result["frames"] = frames;
                    result["outcome"] = "ok";
                    yield break;
                }

                frames++;
                if (frames % 1800 == 1) Say("Heimdall L2 client test: waiting for a player to connect and spawn.");
                yield return null;
            }

            result["frames"] = frames;
            result["outcome"] = "timeout";
        }

        private static void Say(string text)
        {
            try
            {
                Sandbox.Game.MyVisualScriptLogicProvider.SendChatMessage(text, "Heimdall", 0, "Blue");
            }
            catch (Exception)
            {
                // Chat is a convenience for the tester; never fail a step on it.
            }
        }

        private IEnumerator SayOp(Dictionary<string, object> command, Dictionary<string, object> result)
        {
            Say(Vault.Str(command, "text") ?? string.Empty);
            result["outcome"] = "ok";
            yield break;
        }

        private IEnumerator SetOwner(Dictionary<string, object> command, Dictionary<string, object> result)
        {
            if (_player == null) { Refuse(result, "no-player", "run await-player first"); yield break; }
            long root = Convert.ToInt64(Vault.Str(command, "entityId"), CultureInfo.InvariantCulture);
            List<IMyCubeGrid> group = Group(root, Link(Vault.Str(command, "linkType")));
            if (group == null) { Refuse(result, "grid-not-found", "no live grid"); yield break; }
            foreach (IMyCubeGrid grid in group) grid.ChangeGridOwnership(_player.IdentityId, MyOwnershipShareModeEnum.None);
            yield return null;
            result["owner"] = Id(_player.IdentityId);
            result["subjectId"] = SubjectId(group);
            result["outcome"] = "ok";
        }

        private IEnumerator JoinFaction(Dictionary<string, object> command, Dictionary<string, object> result)
        {
            if (_player == null) { Refuse(result, "no-player", "run await-player first"); yield break; }
            IMyFaction faction = MyAPIGateway.Session.Factions.TryGetFactionByTag(Vault.Str(command, "tag") ?? string.Empty);
            if (faction == null) { Refuse(result, "faction-not-found", "no faction with that tag"); yield break; }
            IMyFaction current = MyAPIGateway.Session.Factions.TryGetPlayerFaction(_player.IdentityId);
            if (current != null && current.FactionId != faction.FactionId) MyAPIGateway.Session.Factions.KickMember(current.FactionId, _player.IdentityId);
            MyAPIGateway.Session.Factions.SendJoinRequest(faction.FactionId, _player.IdentityId);
            MyAPIGateway.Session.Factions.AcceptJoin(faction.FactionId, _player.IdentityId);
            int frames = 0;
            while (frames < 600 && !faction.Members.ContainsKey(_player.IdentityId))
            {
                frames++;
                yield return null;
            }

            result["member"] = faction.Members.ContainsKey(_player.IdentityId);
            result["tag"] = faction.Tag;
            result["outcome"] = faction.Members.ContainsKey(_player.IdentityId) ? "ok" : "join-failed";
        }

        private IEnumerator AwaitOccupied(Dictionary<string, object> command, Dictionary<string, object> result)
        {
            long root = Convert.ToInt64(Vault.Str(command, "entityId"), CultureInfo.InvariantCulture);
            int limit;
            if (!int.TryParse(Vault.Str(command, "timeoutFrames") ?? "18000", out limit)) limit = 18000;
            int frames = 0;
            while (frames < limit)
            {
                List<IMyCubeGrid> group = Group(root, Link(Vault.Str(command, "linkType")));
                if (group != null && Occupied(group))
                {
                    result["frames"] = frames;
                    result["outcome"] = "ok";
                    yield break;
                }

                frames++;
                if (frames % 1800 == 1) Say(Vault.Str(command, "prompt") ?? "Heimdall L2 client test: sit in a cockpit of the named grid.");
                yield return null;
            }

            result["frames"] = frames;
            result["outcome"] = "timeout";
        }
    }
}
