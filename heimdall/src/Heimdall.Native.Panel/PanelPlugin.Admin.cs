using System;
using System.Collections.Generic;
using System.Globalization;
using Heimdall.Sdk;
using HeimdallClient;
using Sandbox.Game.Entities;
using Sandbox.Game.World;
using Sandbox.ModAPI;
using VRage.Game.Entity;
using VRage.Game.ModAPI;
using VRage.ModAPI;
using VRageMath;

namespace Heimdall.Native.Panel
{
    /// <summary>
    /// L7-05: the Admin page, for moderators and above. Four SDK commands with
    /// MinimumRank Moderator, so Commands and the Controller check the rank, the
    /// cooldown and write the audit row exactly as for chat:
    /// <c>!panel players</c>, <c>!panel playergrids &lt;steamId&gt;</c>,
    /// <c>!panel inspect &lt;gridId&gt;</c> (profile any grid) and
    /// <c>!panel goto &lt;steamId&gt;</c> (teleport yourself beside a player on this node).
    /// Nothing here changes another player's things.
    /// </summary>
    public sealed partial class PanelPlugin
    {
        private void RegisterAdminCommands()
        {
            _registrations.Add(HeimdallCommands.Register(new CommandInfo(PanelDefaults.PluginWord, "players")
            {
                Usage = "!panel players",
                Summary = "Staff: the players on this server, their faction, seat and grids.",
                CooldownSeconds = AdminView.PlayersCooldownSeconds,
                MinimumRank = HeimdallRank.Moderator
            }, AdminPlayers));
            _registrations.Add(HeimdallCommands.Register(new CommandInfo(PanelDefaults.PluginWord, "playergrids")
            {
                Usage = "!panel playergrids <steamId>",
                Summary = "Staff: one player's grids.",
                CooldownSeconds = AdminView.GridsCooldownSeconds,
                MinimumRank = HeimdallRank.Moderator,
                // L7-13 (L5-19's form): the staff page's Commands list shows the field.
                Args = new List<CommandArg> { new CommandArg("steamId", "steamId", "Player") { Required = true } }
            }, AdminGrids));
            _registrations.Add(HeimdallCommands.Register(new CommandInfo(PanelDefaults.PluginWord, "inspect")
            {
                Usage = "!panel inspect <gridId>",
                Summary = "Staff: grid info for any grid (blocks and PCU by type, owner, size, power, speed, distance).",
                CooldownSeconds = AdminView.InspectCooldownSeconds,
                MinimumRank = HeimdallRank.Moderator,
                Args = new List<CommandArg> { new CommandArg("grid", "entity", "Grid") { Required = true } }
            }, AdminInspect));
            _registrations.Add(HeimdallCommands.Register(new CommandInfo(PanelDefaults.PluginWord, "goto")
            {
                Usage = "!panel goto <steamId>",
                Summary = "Staff: teleport yourself beside a player on this server.",
                CooldownSeconds = AdminView.GotoCooldownSeconds,
                MinimumRank = HeimdallRank.Moderator,
                Args = new List<CommandArg> { new CommandArg("player", "player", "Player") { Required = true } }
            }, AdminGoto));
        }

        private void AdminPlayers(CommandContext context)
        {
            var actor = CharacterOf(ActorIdentity(context));
            var from = actor != null ? actor.PositionComp.GetPosition() : (Vector3D?)null;
            var players = new Dictionary<long, AdminPlayer>();
            var online = new List<IMyPlayer>();
            MyAPIGateway.Players.GetPlayers(online);
            foreach (var player in online)
            {
                Add(players, player.IdentityId, player.SteamUserId);
            }

            if (_report.LabInject)
            {
                foreach (var body in LabBodies())
                {
                    Add(players, body.Key, MyAPIGateway.Players.TryGetSteamId(body.Key));
                }
            }

            var factions = MyAPIGateway.Session.Factions;
            foreach (var p in players.Values)
            {
                var identity = MySession.Static.Players.TryGetIdentity(p.Identity);
                p.Name = identity != null ? identity.DisplayName ?? string.Empty : "?";
                var faction = factions != null ? factions.TryGetPlayerFaction(p.Identity) : null;
                p.Faction = faction != null ? faction.Tag ?? string.Empty : string.Empty;
                var character = CharacterOf(p.Identity);
                p.HasBody = character != null;
                if (character != null && from.HasValue)
                {
                    p.DistanceM = Vector3D.Distance(from.Value, character.PositionComp.GetPosition());
                }

                var seat = character != null ? character.Parent as MyCubeBlock : null;
                p.Seat = seat != null && seat.CubeGrid != null ? seat.CubeGrid.DisplayName ?? string.Empty : string.Empty;
            }

            // One pass over the grids for everyone's counts.
            var scanned = 0;
            foreach (var entity in MyEntities.GetEntities())
            {
                var grid = entity as MyCubeGrid;
                if (grid == null || grid.Closed || grid.IsPreview || grid.Projector != null || ++scanned > PanelGrids.MaxGridsScanned)
                {
                    continue;
                }

                AdminPlayer owner;
                if (grid.BigOwners != null && grid.BigOwners.Count > 0 && players.TryGetValue(grid.BigOwners[0], out owner))
                {
                    owner.Grids++;
                    owner.Blocks += grid.BlocksCount;
                    owner.Pcu += grid.BlocksPCU;
                }
            }

            var list = new List<AdminPlayer>(players.Values);
            AdminView.Sort(list);
            Keep(context.RequestId, new PanelResponse
            {
                Op = HeimdallPanelMessage.OpAdminPlayers,
                Status = HeimdallPanelMessage.StatusOk,
                Text = list.Count == 0 ? "No players on this server." : string.Empty,
                Meta = "players=" + N(list.Count) + ";actorBody=" + (actor != null ? "1" : "0"),
                Columns = AdminView.Columns,
                Cells = AdminView.Cells(list)
            });
            context.Reply(AdminView.ChatText(list), "players=" + N(list.Count));
        }

        private static void Add(Dictionary<long, AdminPlayer> players, long identity, ulong steamId)
        {
            if (identity != 0 && !players.ContainsKey(identity))
            {
                players[identity] = new AdminPlayer { Identity = identity, SteamId = steamId };
            }
        }

        private void AdminGrids(CommandContext context)
        {
            ulong steam;
            if (!AdminView.TrySteamId(context.Arguments, out steam))
            {
                context.Fail("Usage: !panel playergrids <steamId> (the number from !panel players).", "bad-argument");
                return;
            }

            var identity = MyAPIGateway.Players.TryGetIdentityId(steam);
            if (identity == 0)
            {
                context.Fail("That player has never been on this server.", "unknown-player;steamId=" + steam.ToString(CultureInfo.InvariantCulture));
                return;
            }

            var actor = CharacterOf(ActorIdentity(context));
            int scanned;
            var rows = PanelGrids.Owned(identity, actor != null ? actor.PositionComp.GetPosition() : (Vector3D?)null, out scanned);
            var blocks = 0;
            var pcu = 0;
            foreach (var row in rows)
            {
                blocks += row.Blocks;
                pcu += row.Pcu;
            }

            var found = MySession.Static.Players.TryGetIdentity(identity);
            Keep(context.RequestId, new PanelResponse
            {
                Op = HeimdallPanelMessage.OpAdminGrids,
                Status = HeimdallPanelMessage.StatusOk,
                Text = rows.Count == 0 ? "That player owns no grids here." : string.Empty,
                Meta = "steamId=" + steam.ToString(CultureInfo.InvariantCulture) + ";name=" + HeimdallPanelMessage.MetaValue(GridTable.Clean(found != null ? found.DisplayName : "?", 40))
                    + ";grids=" + N(rows.Count) + ";blocks=" + N(blocks) + ";pcu=" + N(pcu),
                Columns = GridTable.Columns,
                Cells = GridTable.Cells(rows)
            });
            context.Reply(GridTable.ChatText(rows, 8), "playergrids;steamId=" + steam.ToString(CultureInfo.InvariantCulture) + ";grids=" + N(rows.Count));
        }

        private void AdminInspect(CommandContext context)
        {
            long entityId;
            if (!PanelDefaults.TryEntityId(context.Arguments, out entityId))
            {
                context.Fail("Usage: !panel inspect <gridId>.", "bad-argument");
                return;
            }

            MyEntity entity;
            var grid = MyEntities.TryGetEntityById(entityId, out entity) ? entity as MyCubeGrid : null;
            if (grid == null || grid.Closed || grid.MarkedForClose)
            {
                context.Fail("That grid no longer exists.", "grid-gone;grid=" + entityId.ToString(CultureInfo.InvariantCulture));
                return;
            }

            // The owner's mechanical group, as the player's own Profile shows it; an unowned grid alone.
            var owner = grid.BigOwners != null && grid.BigOwners.Count > 0 ? grid.BigOwners[0] : 0;
            string meta;
            var actorBody = CharacterOf(ActorIdentity(context));
            var profile = PanelGrids.Profile(grid, owner, out meta, owner == 0, actorBody != null ? actorBody.PositionComp.GetPosition() : (Vector3D?)null);
            Keep(context.RequestId, new PanelResponse
            {
                Op = HeimdallPanelMessage.OpAdminInspect,
                Status = HeimdallPanelMessage.StatusOk,
                Text = string.Empty,
                Meta = meta + ";grid=" + entityId.ToString(CultureInfo.InvariantCulture) + ";owner=" + owner.ToString(CultureInfo.InvariantCulture)
                    + ";cooldownSeconds=" + N(AdminView.InspectCooldownSeconds),
                Columns = GridProfile.Columns,
                Cells = profile.Cells()
            });
            context.Reply(profile.ChatText(grid.DisplayName), "inspected;grid=" + entityId.ToString(CultureInfo.InvariantCulture) + ";owner=" + owner.ToString(CultureInfo.InvariantCulture));
        }

        private void AdminGoto(CommandContext context)
        {
            ulong steam;
            if (!AdminView.TrySteamId(context.Arguments, out steam))
            {
                context.Fail("Usage: !panel goto <steamId> (the number from !panel players).", "bad-argument");
                return;
            }

            var actorIdentity = ActorIdentity(context);
            var targetIdentity = MyAPIGateway.Players.TryGetIdentityId(steam);
            var actor = CharacterOf(actorIdentity);
            var target = targetIdentity != 0 ? CharacterOf(targetIdentity) : null;
            var verdict = AdminView.Goto(actor != null, actor != null && actor.Parent != null, targetIdentity != 0, target != null, steam == context.ActorSteamId);
            if (!verdict.Allowed)
            {
                context.Fail(verdict.Text, verdict.Code + ";steamId=" + steam.ToString(CultureInfo.InvariantCulture));
                return;
            }

            var matrix = target.WorldMatrix;
            var near = matrix.Translation + matrix.Backward * AdminView.GotoOffsetM;
            // L7-15 (CONCEALMENT.md 5.2): an instant arrival. Reveal what is concealed around the destination
            // first, so the free-place search sees every grid's body and nobody lands inside a paused one.
            var conceal = ConcealSlot.Find();
            var revealed = conceal != null ? conceal.RevealNear(near.X, near.Y, near.Z, conceal.RevealDistance(), "panel goto " + context.RequestId) : -1;
            var spot =MyAPIGateway.Entities.FindFreePlace(near, 1.5f, 20, 5, 1f) ?? near;
            var from = actor.PositionComp.GetPosition();
            ((IMyEntity)actor).SetPosition(spot);
            if (actor.Physics != null)
            {
                actor.Physics.LinearVelocity = target.Physics != null ? target.Physics.LinearVelocity : Vector3.Zero;
            }

            var found = MySession.Static.Players.TryGetIdentity(targetIdentity);
            var name = GridTable.Clean(found != null ? found.DisplayName : "?", 40);
            var text = "Teleported to " + name + " (" + TeleportRules.DistanceText(Vector3D.Distance(from, spot)) + ").";
            _report.Write("goto-done", "actor", actorIdentity, "target", targetIdentity, "fromM", Math.Round(Vector3D.Distance(from, spot)),
                "toTargetM", Math.Round(Vector3D.Distance(actor.PositionComp.GetPosition(), target.PositionComp.GetPosition()), 1), "revealed", revealed);
            Keep(context.RequestId, new PanelResponse { Op = HeimdallPanelMessage.OpAdminGoto, Status = HeimdallPanelMessage.StatusOk, Text = text, Meta = "steamId=" + steam.ToString(CultureInfo.InvariantCulture) });
            context.Reply(text, "goto;steamId=" + steam.ToString(CultureInfo.InvariantCulture) + ";fromM=" + Math.Round(Vector3D.Distance(from, spot)).ToString(CultureInfo.InvariantCulture));
        }

        private static long ActorIdentity(CommandContext context)
        {
            var identity = context.ActorIdentityId;
            if (identity == 0 && context.ActorSteamId != 0 && MyAPIGateway.Players != null)
            {
                identity = MyAPIGateway.Players.TryGetIdentityId(context.ActorSteamId);
            }

            return identity;
        }
    }
}
