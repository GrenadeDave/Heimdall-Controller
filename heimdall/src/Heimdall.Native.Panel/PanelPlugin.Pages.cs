using System;
using System.Collections.Generic;
using System.Globalization;
using Heimdall.Sdk;
using HeimdallClient;
using Sandbox.Game.Entities;
using Sandbox.Game.Entities.Character;
using Sandbox.Game.World;
using Sandbox.ModAPI;
using VRage;
using VRage.Game;
using VRage.Game.ModAPI;
using VRage.ModAPI;
using VRage.ObjectBuilders;
using VRageMath;

namespace Heimdall.Native.Panel
{
    /// <summary>
    /// L7-03: the Block limits, Teleport, Faction and Server rules pages, as SDK
    /// commands (ranks, cooldowns and the audit row come from Commands, like
    /// every panel op). The Backups page needs no handler here: its ops run
    /// L2's own <c>backup.list</c> and <c>backup.restore</c> through the same
    /// invoke slot, and <see cref="PagesFinished"/> turns the list's text into rows.
    /// The rules and formats are engine-free in PanelPages.cs.
    /// </summary>
    public sealed partial class PanelPlugin
    {
        /// <summary>The owner's spawn point on this node, "x,y,z" in world metres. Unset: Teleport says so.</summary>
        private const string SpawnVariable = "HEIMDALL_PANEL_SPAWN";

        private readonly List<long> _labBodies = new List<long>();
        private bool _spawnSet;
        private Vector3D _spawn;

        private void RegisterPageCommands()
        {
            // L7-07b: the spawn point is set by RefreshSwitches (the Controller's panel settings, or the lab's HEIMDALL_PANEL_SPAWN).
            _registrations.Add(HeimdallCommands.Register(new CommandInfo(PanelDefaults.PluginWord, "limits")
            {
                Usage = "!panel limits",
                Summary = "Your PCU and block limits, and where your PCU goes.",
                CooldownSeconds = LimitsView.CooldownSeconds
            }, Limits));
            _registrations.Add(HeimdallCommands.Register(new CommandInfo(PanelDefaults.PluginWord, "faction")
            {
                Usage = "!panel faction",
                Summary = "Your faction: members online and relations.",
                CooldownSeconds = FactionView.CooldownSeconds
            }, Faction));
            _registrations.Add(HeimdallCommands.Register(new CommandInfo(PanelDefaults.PluginWord, "rules")
            {
                Usage = "!panel rules",
                Summary = "This world's settings: speeds, limits, combat and cleanup.",
                CooldownSeconds = RulesView.CooldownSeconds
            }, Rules));
            _registrations.Add(HeimdallCommands.Register(new CommandInfo(PanelDefaults.PluginWord, "spawninfo")
            {
                Usage = "!panel spawninfo",
                Summary = "Whether you can teleport to the spawn point now, and how far it is.",
                CooldownSeconds = TeleportRules.InfoCooldownSeconds
            }, SpawnInfo));
            _registrations.Add(HeimdallCommands.Register(new CommandInfo(PanelDefaults.PluginWord, "spawn")
            {
                Usage = "!panel spawn",
                Summary = "Teleport to the server's spawn point (no hostile player within 1 km).",
                CooldownSeconds = TeleportRules.CooldownSeconds
            }, Spawn));
            _report.Write("page-commands", "spawnSet", _spawnSet, "spawn", _spawnSet ? Coordinates(_spawn) : string.Empty,
                "spawnCooldownSeconds", TeleportRules.CooldownSeconds, "enemyClearanceM", (int)TeleportRules.EnemyClearanceM);
        }

        private void ResetPages()
        {
            _labBodies.Clear();
        }

        /// <summary>A catalog command run from the panel answers with chat text: give the Backups list its rows.</summary>
        private static void PagesFinished(string op, PanelResponse response)
        {
            if (op == HeimdallPanelMessage.OpBackups && response.Status == HeimdallPanelMessage.StatusOk)
            {
                var rows = BackupList.Parse(response.Text);
                response.Columns = BackupList.Columns;
                response.Cells = BackupList.Cells(rows);
                response.Meta = "backups=" + rows.Count.ToString(CultureInfo.InvariantCulture) + ";restore=" + (RestoreOpen() ? "1" : "0");
                // No rows: keep L2's own words ("You have no backups." or why the list is unavailable).
                if (rows.Count > 0)
                {
                    response.Text = string.Empty;
                }
            }
        }

        /// <summary>
        /// Commands' answer to "may the panel run backup.restore?" (slot
        /// <c>heimdall.sdk.v1.invokable</c>, asked of L5 on 30 Nov). Absent, or an
        /// error: no, and the page says restores open soon. The server still
        /// refuses a restore it does not allow, whatever the client shows.
        /// </summary>
        private static bool RestoreOpen()
        {
            var slot = AppDomain.CurrentDomain.GetData(BackupList.InvokableSlot) as Func<string, bool>;
            if (slot == null)
            {
                return false;
            }

            try
            {
                return slot("backup.restore");
            }
            catch (Exception)
            {
                return false;
            }
        }

        // ---- Block limits -------------------------------------------------

        private void Limits(CommandContext context)
        {
            long identity;
            if (!Identity(context, out identity))
            {
                return;
            }

            var facts = LimitFacts(identity);
            Keep(context.RequestId, new PanelResponse
            {
                Op = HeimdallPanelMessage.OpLimits,
                Status = HeimdallPanelMessage.StatusOk,
                Text = LimitsView.Enabled(facts) ? string.Empty : "This world has no block limits.",
                Meta = LimitsView.Meta(facts),
                Columns = LimitsView.Columns,
                Cells = LimitsView.Cells(facts)
            });
            context.Reply(LimitsView.ChatText(facts), "limits;mode=" + facts.Mode + ";pcu=" + N(facts.PcuUsed) + ";types=" + N(facts.Types.Count));
        }

        private static LimitFacts LimitFacts(long identity)
        {
            var session = MySession.Static;
            var settings = session.Settings;
            var facts = new LimitFacts { Mode = settings.BlockLimitsEnabled.ToString(), MaxGridSize = Math.Max(0, settings.MaxGridSize) };
            if (settings.BlockLimitsEnabled == MyBlockLimitsEnabledEnum.NONE)
            {
                return facts;
            }

            MyBlockLimits limits = null;
            var found = session.Players.TryGetIdentity(identity);
            switch (settings.BlockLimitsEnabled)
            {
                case MyBlockLimitsEnabledEnum.GLOBALLY:
                    limits = session.GlobalBlockLimits;
                    break;
                case MyBlockLimitsEnabledEnum.PER_FACTION:
                    var faction = session.Factions.TryGetPlayerFaction(identity) as MyFaction;
                    if (faction != null)
                    {
                        limits = faction.BlockLimits;
                        facts.FactionTag = faction.Tag ?? string.Empty;
                    }
                    else if (found != null)
                    {
                        // No faction yet: the engine counts the player's own until they join one.
                        limits = found.BlockLimits;
                    }

                    break;
                default:
                    limits = found != null ? found.BlockLimits : null;
                    break;
            }

            if (limits == null)
            {
                return facts;
            }

            facts.PcuUsed = limits.PCUBuilt;
            facts.PcuMax = limits.PCU + limits.PCUBuilt;
            facts.BlocksUsed = limits.BlocksBuilt;
            facts.BlocksMax = Math.Max(0, limits.MaxBlocks);
            var typeLimits = settings.BlockTypeLimits != null ? settings.BlockTypeLimits.Dictionary : null;
            if (typeLimits != null)
            {
                foreach (var pair in typeLimits)
                {
                    MyBlockLimits.MyTypeLimitData built;
                    var used = limits.BlockTypeBuilt.TryGetValue(pair.Key, out built) && built != null ? built.BlocksBuilt : 0;
                    facts.Types.Add(new LimitType { Type = pair.Key, Used = used, Limit = session.GetBlockTypeLimit(pair.Key) });
                }
            }

            foreach (var grid in limits.BlocksBuiltByGrid.Values)
            {
                if (grid != null)
                {
                    facts.Grids.Add(new LimitGrid { EntityId = grid.EntityId, Name = grid.GridName ?? string.Empty, Blocks = grid.BlocksBuilt, Pcu = grid.PCUBuilt });
                }
            }

            return facts;
        }

        // ---- Faction ------------------------------------------------------

        private void Faction(CommandContext context)
        {
            long identity;
            if (!Identity(context, out identity))
            {
                return;
            }

            var facts = FactionFacts(identity);
            Keep(context.RequestId, new PanelResponse
            {
                Op = HeimdallPanelMessage.OpFaction,
                Status = HeimdallPanelMessage.StatusOk,
                Text = facts.InFaction ? string.Empty : "You are not in a faction. Join or found one in the game's Factions screen.",
                Meta = FactionView.Meta(facts),
                Columns = FactionView.Columns,
                Cells = FactionView.Cells(facts)
            });
            context.Reply(FactionView.ChatText(facts), facts.InFaction ? "faction;tag=" + HeimdallPanelMessage.MetaValue(facts.Tag) + ";members=" + N(facts.Members.Count) : "faction;none");
        }

        private FactionFacts FactionFacts(long identity)
        {
            var facts = new FactionFacts { ActorIdentity = identity };
            var factions = MyAPIGateway.Session.Factions;
            var mine = factions != null ? factions.TryGetPlayerFaction(identity) : null;
            if (mine == null)
            {
                return facts;
            }

            facts.InFaction = true;
            facts.Tag = mine.Tag ?? string.Empty;
            facts.Name = mine.Name ?? string.Empty;
            facts.AcceptHumans = mine.AcceptHumans;
            facts.AutoAcceptMember = mine.AutoAcceptMember;
            facts.JoinRequests = mine.JoinRequests.Count;
            var online = OnlineIdentities();
            foreach (var pair in mine.Members)
            {
                var member = MySession.Static.Players.TryGetIdentity(pair.Key);
                facts.Members.Add(new FactionMemberFacts
                {
                    Identity = pair.Key,
                    Name = member != null ? member.DisplayName ?? string.Empty : "?",
                    Founder = pair.Value.IsFounder,
                    Leader = pair.Value.IsLeader,
                    Online = online.Contains(pair.Key)
                });
            }

            foreach (var other in factions.Factions.Values)
            {
                if (other == null || other.FactionId == mine.FactionId)
                {
                    continue;
                }

                facts.Relations.Add(new FactionRelationFacts
                {
                    Tag = other.Tag ?? string.Empty,
                    Name = other.Name ?? string.Empty,
                    Relation = factions.GetRelationBetweenFactions(mine.FactionId, other.FactionId).ToString(),
                    Npc = other.IsEveryoneNpc()
                });
            }

            return facts;
        }

        private HashSet<long> OnlineIdentities()
        {
            var online = new HashSet<long>();
            var players = new List<IMyPlayer>();
            MyAPIGateway.Players.GetPlayers(players);
            foreach (var player in players)
            {
                online.Add(player.IdentityId);
            }

            if (_report.LabInject)
            {
                // The lab's players have bodies but no connection; count a living lab body as online.
                foreach (var body in LabBodies())
                {
                    online.Add(body.Key);
                }
            }

            return online;
        }

        // ---- Server rules -------------------------------------------------

        private void Rules(CommandContext context)
        {
            var rows = RuleRows();
            Keep(context.RequestId, new PanelResponse
            {
                Op = HeimdallPanelMessage.OpRules,
                Status = HeimdallPanelMessage.StatusOk,
                Text = string.Empty,
                Meta = "rows=" + N(rows.Count) + ";world=" + HeimdallPanelMessage.MetaValue(GridTable.Clean(MySession.Static.Name, 64)),
                Columns = RulesView.Columns,
                Cells = RulesView.Cells(rows)
            });
            context.Reply(RulesView.ChatText(rows), "rules;rows=" + N(rows.Count));
        }

        private List<RuleRow> RuleRows()
        {
            var s = MySession.Static.Settings;
            var rows = new List<RuleRow>();
            rows.Add(new RuleRow("World", "Game mode", s.GameMode.ToString()));
            rows.Add(new RuleRow("World", "Max players", RulesView.Count(s.MaxPlayers, "No limit")));
            rows.Add(new RuleRow("World", "World size", s.WorldSizeKm > 0 ? s.WorldSizeKm.ToString(CultureInfo.InvariantCulture) + " km" : "Unlimited"));
            rows.Add(new RuleRow("World", "View distance", s.ViewDistance.ToString(CultureInfo.InvariantCulture) + " m"));
            rows.Add(new RuleRow("World", "Sync distance", s.SyncDistance.ToString(CultureInfo.InvariantCulture) + " m"));
            rows.Add(new RuleRow("World", "Autosave", RulesView.Minutes(s.AutoSave ? s.AutoSaveInMinutes : 0)));
            rows.Add(new RuleRow("Speeds", "Inventory size", RulesView.Times(s.InventorySizeMultiplier)));
            rows.Add(new RuleRow("Speeds", "Assembler speed", RulesView.Times(s.AssemblerSpeedMultiplier)));
            rows.Add(new RuleRow("Speeds", "Assembler efficiency", RulesView.Times(s.AssemblerEfficiencyMultiplier)));
            rows.Add(new RuleRow("Speeds", "Refinery speed", RulesView.Times(s.RefinerySpeedMultiplier)));
            rows.Add(new RuleRow("Speeds", "Welder speed", RulesView.Times(s.WelderSpeedMultiplier)));
            rows.Add(new RuleRow("Speeds", "Grinder speed", RulesView.Times(s.GrinderSpeedMultiplier)));
            rows.Add(new RuleRow("Speeds", "Hack speed", RulesView.Times(s.HackSpeedMultiplier)));
            rows.Add(new RuleRow("Limits", "Block limits", LimitsView.ModeText(s.BlockLimitsEnabled.ToString())));
            if (s.BlockLimitsEnabled != MyBlockLimitsEnabledEnum.NONE)
            {
                rows.Add(new RuleRow("Limits", "PCU", RulesView.Count(s.TotalPCU, "No limit")));
                rows.Add(new RuleRow("Limits", "Blocks per player", RulesView.Count(s.MaxBlocksPerPlayer, "No limit")));
            }

            rows.Add(new RuleRow("Limits", "Max grid size", RulesView.Count(s.MaxGridSize, "No limit")));
            rows.Add(new RuleRow("Limits", "Floating objects", RulesView.Count(s.MaxFloatingObjects, "No limit")));
            rows.Add(new RuleRow("Combat", "Weapons", RulesView.OnOff(s.WeaponsEnabled)));
            rows.Add(new RuleRow("Combat", "Friendly fire", RulesView.OnOff(s.EnableFriendlyFire)));
            rows.Add(new RuleRow("Combat", "Turrets hit friends", RulesView.OnOff(s.EnableTurretsFriendlyFire)));
            rows.Add(new RuleRow("Combat", "Destructible blocks", RulesView.OnOff(s.DestructibleBlocks)));
            rows.Add(new RuleRow("Combat", "Voxel destruction", RulesView.OnOff(s.EnableVoxelDestruction)));
            rows.Add(new RuleRow("Play", "Copy and paste", RulesView.OnOff(s.EnableCopyPaste)));
            rows.Add(new RuleRow("Play", "Spectator", RulesView.OnOff(s.EnableSpectator)));
            rows.Add(new RuleRow("Play", "Third person", RulesView.OnOff(s.Enable3rdPersonView)));
            rows.Add(new RuleRow("Play", "Jetpack", RulesView.OnOff(s.EnableJetpack)));
            rows.Add(new RuleRow("Play", "Oxygen", RulesView.OnOff(s.EnableOxygen)));
            rows.Add(new RuleRow("Play", "Scripts", RulesView.OnOff(s.EnableIngameScripts)));
            rows.Add(new RuleRow("Play", "Economy", RulesView.OnOff(s.EnableEconomy)));
            rows.Add(new RuleRow("NPCs", "Cargo ships", RulesView.OnOff(s.CargoShipsEnabled)));
            rows.Add(new RuleRow("NPCs", "Encounters", RulesView.OnOff(s.EnableEncounters)));
            rows.Add(new RuleRow("NPCs", "Drones", RulesView.OnOff(s.EnableDrones)));
            rows.Add(new RuleRow("NPCs", "Spiders", RulesView.OnOff(s.EnableSpiders)));
            rows.Add(new RuleRow("Cleanup", "Respawn ships removed", RulesView.OnOff(s.RespawnShipDelete)));
            rows.Add(new RuleRow("Cleanup", "Trash removal", RulesView.OnOff(s.TrashRemovalEnabled)));
            rows.Add(new RuleRow("Cleanup", "Old identities removed", s.RemoveOldIdentitiesH > 0 ? s.RemoveOldIdentitiesH.ToString(CultureInfo.InvariantCulture) + " h offline" : "Off"));
            rows.Add(new RuleRow("Heimdall", "Arcade (Games page)", _gamesOn ? "On" : "Off"));
            rows.Add(new RuleRow("Heimdall", "Fix ship", !_fixOn ? "Off" : !FixAvailable() ? "Off (no backups here)" : "On, every " + (FixRules.CooldownSeconds / 60).ToString(CultureInfo.InvariantCulture) + " min (default)"));
            var keepHours = _keepHours;
            rows.Add(new RuleRow("Heimdall", "Keep respawn ship", keepHours > 0 ? "Once per " + keepHours.ToString(CultureInfo.InvariantCulture) + " h" : "No limit"));
            rows.Add(new RuleRow("Heimdall", "Teleport to spawn", _spawnSet ? "On, every " + (TeleportRules.CooldownSeconds / 60).ToString(CultureInfo.InvariantCulture) + " min (default)" : "Not set up"));
            return rows;
        }

        // ---- Teleport to spawn --------------------------------------------

        private void SpawnInfo(CommandContext context)
        {
            long identity;
            if (!Identity(context, out identity))
            {
                return;
            }

            var facts = TeleportFacts(identity);
            var verdict = TeleportRules.Check(facts);
            var distance = facts.SpawnSet && facts.HasCharacter ? TeleportRules.Distance(facts) : -1;
            var text = TeleportRules.InfoText(verdict, distance);
            Keep(context.RequestId, new PanelResponse
            {
                Op = HeimdallPanelMessage.OpSpawnInfo,
                Status = HeimdallPanelMessage.StatusOk,
                Text = text,
                Meta = "spawn=" + (facts.SpawnSet ? "set" : "none") + ";ready=" + (verdict.Allowed ? "1" : "0") + ";reason=" + (verdict.Code ?? "ok")
                    + ";distanceM=" + (distance < 0 ? "-1" : Math.Round(distance).ToString(CultureInfo.InvariantCulture))
                    + ";cooldownSeconds=" + N(TeleportRules.CooldownSeconds) + ";enemyClearanceM=" + N((int)TeleportRules.EnemyClearanceM)
            });
            context.Reply(text, "spawninfo;" + (verdict.Code ?? "ready"));
        }

        private void Spawn(CommandContext context)
        {
            long identity;
            if (!Identity(context, out identity))
            {
                return;
            }

            var facts = TeleportFacts(identity);
            var verdict = TeleportRules.Check(facts);
            if (!verdict.Allowed)
            {
                _report.Write("spawn-refused", "identity", identity, "reason", verdict.Code);
                context.Fail(verdict.Text, verdict.Code);
                return;
            }

            var character = CharacterOf(identity);
            var from = character.PositionComp.GetPosition();
            var target = MyAPIGateway.Entities.FindFreePlace(_spawn, 2f, 20, 5, 1f) ?? _spawn;
            ((IMyEntity)character).SetPosition(target);
            if (character.Physics != null)
            {
                character.Physics.LinearVelocity = Vector3.Zero;
                character.Physics.AngularVelocity = Vector3.Zero;
            }

            var moved = Vector3D.Distance(character.PositionComp.GetPosition(), target);
            var travelled = Vector3D.Distance(from, target);
            _report.Write("spawn-done", "identity", identity, "fromM", Math.Round(travelled), "offsetM", Math.Round(Vector3D.Distance(target, _spawn), 1), "error", Math.Round(moved, 2));
            var text = "Teleported to the spawn point (" + TeleportRules.DistanceText(travelled) + ").";
            Keep(context.RequestId, new PanelResponse
            {
                Op = HeimdallPanelMessage.OpSpawn,
                Status = HeimdallPanelMessage.StatusOk,
                Text = text,
                Meta = "distanceM=" + Math.Round(travelled).ToString(CultureInfo.InvariantCulture) + ";cooldownSeconds=" + N(TeleportRules.CooldownSeconds)
            });
            context.Reply(text, "teleported;fromM=" + Math.Round(travelled).ToString(CultureInfo.InvariantCulture) + ";to=" + Coordinates(target));
        }

        private TeleportFacts TeleportFacts(long identity)
        {
            var facts = new TeleportFacts { ActorIdentity = identity, SpawnSet = _spawnSet, SpawnX = _spawn.X, SpawnY = _spawn.Y, SpawnZ = _spawn.Z };
            var character = CharacterOf(identity);
            if (character == null)
            {
                return facts;
            }

            facts.HasCharacter = true;
            facts.Seated = character.Parent != null;
            var at = character.PositionComp.GetPosition();
            facts.X = at.X;
            facts.Y = at.Y;
            facts.Z = at.Z;
            var factions = MyAPIGateway.Session.Factions;
            foreach (var body in Bodies())
            {
                if (body.Key == identity)
                {
                    continue;
                }

                var distance = Vector3D.Distance(body.Value.PositionComp.GetPosition(), at);
                if (distance <= TeleportRules.EnemyClearanceM)
                {
                    facts.Nearby.Add(new NearbyPlayer { Identity = body.Key, DistanceM = distance, Hostile = PanelGroup.Hostile(factions, identity, body.Key) });
                }
            }

            return facts;
        }

        /// <summary>The player's living character on this node, or null.</summary>
        private static MyCharacter CharacterOf(long identity)
        {
            var found = MySession.Static.Players.TryGetIdentity(identity);
            var character = found != null ? found.Character : null;
            return character != null && !character.IsDead && !character.MarkedForClose && !character.Closed ? character : null;
        }

        /// <summary>Living player bodies: online players, and in the lab the bodies it made.</summary>
        private List<KeyValuePair<long, MyCharacter>> Bodies()
        {
            var bodies = new List<KeyValuePair<long, MyCharacter>>();
            var players = new List<IMyPlayer>();
            MyAPIGateway.Players.GetPlayers(players);
            foreach (var player in players)
            {
                var character = CharacterOf(player.IdentityId);
                if (character != null)
                {
                    bodies.Add(new KeyValuePair<long, MyCharacter>(player.IdentityId, character));
                }
            }

            if (_report.LabInject)
            {
                bodies.AddRange(LabBodies());
            }

            return bodies;
        }

        private List<KeyValuePair<long, MyCharacter>> LabBodies()
        {
            var bodies = new List<KeyValuePair<long, MyCharacter>>();
            foreach (var identity in _labBodies)
            {
                var character = CharacterOf(identity);
                if (character != null)
                {
                    bodies.Add(new KeyValuePair<long, MyCharacter>(identity, character));
                }
            }

            return bodies;
        }

        private static string Coordinates(Vector3D at)
        {
            return at.X.ToString("0.0", CultureInfo.InvariantCulture) + "," + at.Y.ToString("0.0", CultureInfo.InvariantCulture) + "," + at.Z.ToString("0.0", CultureInfo.InvariantCulture);
        }

        // ---- lab (lab build with HEIMDALL_PANEL_LAB_INJECT only) -----------

        /// <summary>
        /// body: a character for a lab identity at x,y,z (the lab has no game
        /// client). faction: found a faction (tag, name) with the identity as
        /// founder. war: declare war from tag to other. where: report a body.
        /// </summary>
        private bool LabPageEntry(string kind, string file, ulong steam, Dictionary<string, object> entry)
        {
            if (kind != "body" && kind != "faction" && kind != "war" && kind != "where" && kind != "join")
            {
                return false;
            }

            var identity = MyAPIGateway.Players.TryGetIdentityId(steam);
            if (identity == 0)
            {
                _report.Write("lab-" + kind, "file", file, "ok", false, "reason", "no-identity");
                return true;
            }

            var factions = MyAPIGateway.Session.Factions;
            if (kind == "body")
            {
                var at = new Vector3D(Number(entry, "x"), Number(entry, "y"), Number(entry, "z"));
                var existing = CharacterOf(identity);
                if (existing != null)
                {
                    ((IMyEntity)existing).SetPosition(at);
                }
                else
                {
                    var builder = new MyObjectBuilder_Character
                    {
                        CharacterModel = "Default_Astronaut",
                        SubtypeName = "Default_Astronaut",
                        OwningPlayerIdentityId = identity,
                        DampenersEnabled = true,
                        JetpackEnabled = true,
                        PersistentFlags = MyPersistentEntityFlags2.InScene | MyPersistentEntityFlags2.Enabled | MyPersistentEntityFlags2.CastShadows,
                        PositionAndOrientation = new MyPositionAndOrientation(at, Vector3.Forward, Vector3.Up)
                    };
                    var entity = MyAPIGateway.Entities.CreateFromObjectBuilderAndAdd(builder) as MyCharacter;
                    var found = MySession.Static.Players.TryGetIdentity(identity);
                    if (entity != null && found != null)
                    {
                        found.ChangeCharacter(entity);
                    }
                }

                if (!_labBodies.Contains(identity))
                {
                    _labBodies.Add(identity);
                }

                var body = CharacterOf(identity);
                _report.Write("lab-body", "file", file, "identity", identity, "ok", body != null, "at", body != null ? Coordinates(body.PositionComp.GetPosition()) : string.Empty);
                return true;
            }

            if (kind == "where")
            {
                var body = CharacterOf(identity);
                _report.Write("lab-where", "file", file, "identity", identity, "ok", body != null, "at", body != null ? Coordinates(body.PositionComp.GetPosition()) : string.Empty,
                    "toSpawnM", body != null && _spawnSet ? Math.Round(Vector3D.Distance(body.PositionComp.GetPosition(), _spawn), 1) : -1);
                return true;
            }

            if (kind == "faction")
            {
                var tag = Text(entry, "tag");
                if (factions.TryGetFactionByTag(tag) == null)
                {
                    factions.CreateFaction(identity, tag, Text(entry, "name"), "Heimdall panel lab", string.Empty);
                }

                var made = factions.TryGetFactionByTag(tag);
                _report.Write("lab-faction", "file", file, "identity", identity, "tag", tag, "ok", made != null && made.IsMember(identity), "id", made != null ? made.FactionId : 0);
                return true;
            }

            if (kind == "join")
            {
                var target = factions.TryGetFactionByTag(Text(entry, "tag"));
                if (target != null && !target.IsMember(identity))
                {
                    factions.SendJoinRequest(target.FactionId, identity);
                    factions.AcceptJoin(target.FactionId, identity);
                }

                _report.Write("lab-join", "file", file, "identity", identity, "tag", Text(entry, "tag"), "ok", target != null && target.IsMember(identity));
                return true;
            }

            var from = factions.TryGetFactionByTag(Text(entry, "tag"));
            var to = factions.TryGetFactionByTag(Text(entry, "other"));
            if (from != null && to != null)
            {
                factions.DeclareWar(from.FactionId, to.FactionId);
            }

            _report.Write("lab-war", "file", file, "tag", Text(entry, "tag"), "other", Text(entry, "other"),
                "relation", from != null && to != null ? factions.GetRelationBetweenFactions(from.FactionId, to.FactionId).ToString() : "none");
            return true;
        }

        private static double Number(Dictionary<string, object> entry, string key)
        {
            double value;
            return double.TryParse(Text(entry, key), NumberStyles.Float, CultureInfo.InvariantCulture, out value) ? value : 0;
        }
    }
}
