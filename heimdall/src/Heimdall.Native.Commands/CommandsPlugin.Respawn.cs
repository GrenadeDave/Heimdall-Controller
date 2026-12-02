using System;
using System.Collections;
using System.Collections.Generic;
using System.Globalization;
using System.IO;
using System.Reflection;
using Sandbox.Game.Entities;
using Sandbox.Game.Entities.Cube;
using Sandbox.Game.World;
using Sandbox.ModAPI;
using SpaceEngineers.Game.World;
using VRage.Game;
using VRage.Game.Components;
using VRage.Game.Entity;
using VRage.Game.ModAPI;

namespace Heimdall.Native.Commands
{
    /// <summary>
    /// L5 slice H on the game thread: shared faction respawn. The rules are in
    /// <see cref="RespawnRules"/>; this layer reads the live block and faction state,
    /// keeps the grants file, sweeps grants, and reports to the Controller.
    /// </summary>
    public sealed partial class CommandsPlugin
    {
        private const int RespawnSweepMilliseconds = 2000;
        private const int RespawnReportMilliseconds = 30000;
        private readonly RespawnBook _respawn = new RespawnBook();
        private readonly List<Dictionary<string, object>> _respawnEvents = new List<Dictionary<string, object>>();
        private readonly Dictionary<string, long> _labIdentities = new Dictionary<string, long>(StringComparer.OrdinalIgnoreCase);
        private string _respawnPath;
        private string _respawnPatch = "not-installed";
        private bool _respawnDirty = true;
        private long _lastRespawnSweepMs = long.MinValue;
        private long _lastRespawnReportMs = long.MinValue;

        private void InitRespawn(string bridgePath)
        {
            if (string.IsNullOrEmpty(bridgePath))
            {
                return;
            }

            _respawnPath = Path.Combine(Path.GetDirectoryName(Path.GetFullPath(bridgePath)) ?? ".", "respawn-grants.json");
            var loaded = _respawn.Load(_respawnPath);
            _worker.Report("respawn-init", "loaded", loaded.ToString(CultureInfo.InvariantCulture), "file", _respawnPath);
        }

        private RespawnSettings RespawnConfig
        {
            get { return _worker.Settings.Respawn ?? new RespawnSettings(); }
        }

        // ---- facts ----------------------------------------------------------------

        private static SpawnBlockFacts Facts(MyTerminalBlock block, long id)
        {
            var facts = new SpawnBlockFacts { Block = id };
            if (block == null || block.Closed || block.MarkedForClose || block.CubeGrid == null)
            {
                return facts;
            }

            facts.Exists = true;
            facts.Grid = block.CubeGrid.EntityId;
            facts.Name = block.CustomName != null ? block.CustomName.ToString() : string.Empty;
            facts.Owner = block.OwnerId;
            facts.ShareMode = block.IDModule != null ? block.IDModule.ShareMode.ToString() : "None";
            facts.Functional = block.IsFunctional;
            facts.GridBlocks = block.CubeGrid.BlocksCount;
            facts.DataHash = RespawnRules.Hash(block.CustomData);
            facts.OwnerFaction = FactionOf(block.OwnerId);
            return facts;
        }

        private static long FactionOf(long identity)
        {
            if (identity == 0 || MySession.Static == null || MySession.Static.Factions == null)
            {
                return 0;
            }

            var faction = MySession.Static.Factions.TryGetPlayerFaction(identity);
            return faction != null ? faction.FactionId : 0;
        }

        private static long FactionOfTag(string tag)
        {
            var faction = MySession.Static.Factions.TryGetFactionByTag(tag, null);
            return faction != null ? faction.FactionId : 0;
        }

        private static string TagOfFaction(long id)
        {
            var faction = MySession.Static.Factions.TryGetFactionById(id);
            return faction != null ? faction.Tag : null;
        }

        private static string SteamOf(long identity)
        {
            var steam = identity != 0 ? MySession.Static.Players.TryGetSteamId(identity) : 0UL;
            return steam != 0 ? steam.ToString(CultureInfo.InvariantCulture) : string.Empty;
        }

        private static MyTerminalBlock BlockById(long id)
        {
            MyEntity entity;
            return MyEntities.TryGetEntityById(id, out entity) ? entity as MyTerminalBlock : null;
        }

        /// <summary>Unix time in ms (grants, cooldowns and reports; Commands' NowMs counts from year 1).</summary>
        private static long UnixNowMs()
        {
            return DateTimeOffset.UtcNow.ToUnixTimeMilliseconds();
        }

        /// <summary>The block's respawn component, from Keen's own registry of respawn points.</summary>
        private static MyRespawnComponent SpawnOf(long block)
        {
            foreach (var component in MyRespawnComponent.GetAllRespawns())
            {
                if (component != null && component.Entity != null && component.Entity.EntityId == block)
                {
                    return component;
                }
            }

            return null;
        }

        /// <summary>Lab only: run one probe; on an exception, say so in the result instead of failing the whole verb.</summary>
        private readonly List<string> _labErrors = new List<string>();

        private string LabCall(List<string> result, string name, Func<bool> probe)
        {
            try
            {
                return probe() ? "true" : "false";
            }
            catch (Exception error)
            {
                _labErrors.Add(name + "Error");
                _labErrors.Add(error.GetType().Name + " " + CommandWorker.Truncate((error.StackTrace ?? string.Empty).Replace("\r", " ").Replace("\n", " "), 400));
                return "error";
            }
        }

        private static bool IsSpawnBlock(MyTerminalBlock block)
        {
            return block != null && block.Components != null && block.Components.Get<MyRespawnComponent>() != null;
        }

        // ---- edits ----------------------------------------------------------------

        /// <summary>From the patch: a player's client changed a block's Custom Data.</summary>
        internal void OnSpawnBlockEditedBySteam(MyTerminalBlock block, ulong steam)
        {
            if (!IsSpawnBlock(block))
            {
                return;
            }

            var identity = steam != 0 ? MySession.Static.Players.TryGetIdentityId(steam, 0) : 0L;
            OnSpawnBlockEdited(block, identity, steam);
        }

        internal void OnSpawnBlockEdited(MyTerminalBlock block, long identity, ulong steam)
        {
            var facts = Facts(block, block.EntityId);
            var ownerFaction = facts.OwnerFaction != 0 ? MySession.Static.Factions.TryGetFactionById(facts.OwnerFaction) as MyFaction : null;
            var editor = new CustomDataEditor
            {
                Identity = identity,
                Steam = steam,
                IsOwner = identity != 0 && identity == facts.Owner,
                IsOwnerFactionLeader = identity != 0 && ownerFaction != null && (ownerFaction.IsLeader(identity) || ownerFaction.IsFounder(identity))
            };
            string reason;
            RespawnGrant grant;
            var decision = RespawnRules.OnEdit(_respawn, facts, editor, block.CustomData, FactionOfTag, TagOfFaction, SteamOf(facts.Owner),
                RespawnConfig, UnixNowMs(), out reason, out grant);
            _worker.Report("respawn-edit", "block", block.EntityId.ToString(CultureInfo.InvariantCulture), "editor", identity.ToString(CultureInfo.InvariantCulture),
                "owner", facts.Owner.ToString(CultureInfo.InvariantCulture), "decision", decision.ToString(), "reason", reason ?? string.Empty,
                "factions", grant != null ? string.Join(",", grant.Tags.ToArray()) : string.Empty);
            switch (decision)
            {
                case RespawnDecision.Granted:
                    RespawnEvent("grant", grant, 0, reason);
                    break;
                case RespawnDecision.Revoked:
                    RespawnEvent("revoke", grant, 0, reason);
                    break;
                case RespawnDecision.Refused:
                    var refused = new RespawnGrant { Block = block.EntityId, Grid = facts.Grid, Grantor = facts.Owner, GrantorSteam = SteamOf(facts.Owner) };
                    RespawnEvent("refused", refused, identity, reason);
                    break;
            }
        }

        // ---- respawn --------------------------------------------------------------

        /// <summary>From the patch, where Keen said no: does a valid grant let this player spawn here?</summary>
        internal bool SharedSpawnAllowed(MyRespawnComponent component, long player)
        {
            var block = component.Entity;
            if (block == null)
            {
                return false;
            }

            var grant = _respawn.Find(block.EntityId);
            if (grant == null)
            {
                return false;
            }

            var facts = Facts(block, block.EntityId);
            var playerFaction = FactionOf(player);
            var friendly = playerFaction != 0 && grant.GrantorFaction != 0 && MySession.Static.Factions.AreFactionsFriends(grant.GrantorFaction, playerFaction);
            var refusal = RespawnRules.Refusal(grant, facts, player, playerFaction, friendly, RespawnConfig, _respawn, UnixNowMs());
            if (refusal != null && RespawnRules.Invalid(grant, facts) != null)
            {
                // A fact changed (owner, grid, faction, Custom Data...): the grant is gone.
                _respawn.Revoke(grant.Block);
                RespawnEvent("revoke", grant, 0, refusal);
            }

            return refusal == null;
        }

        /// <summary>From the patch: a player is about to spawn at <paramref name="component"/>.</summary>
        internal void OnRespawnAt(MyRespawnComponent component, long player)
        {
            if (player == 0 || component == null || component.Entity == null)
            {
                return;
            }

            RespawnPatch.Bypass = true;
            bool own;
            try
            {
                own = component.CanPlayerSpawn(player, true);
            }
            finally
            {
                RespawnPatch.Bypass = false;
            }

            if (own)
            {
                return;
            }

            var grant = _respawn.Find(component.Entity.EntityId);
            if (grant == null || !SharedSpawnAllowed(component, player))
            {
                return;
            }

            var cooldown = RespawnConfig.CooldownSeconds;
            if (cooldown > 0)
            {
                _respawn.StartCooldown(player, grant.Block, UnixNowMs() + cooldown * 1000L);
            }

            RespawnEvent("use", grant, player, "shared-respawn");
        }

        // ---- tick -----------------------------------------------------------------

        private void RespawnTick()
        {
            var now = UnixNowMs();
            long revoke;
            while (_worker.TryTakeRespawnRevoke(out revoke))
            {
                var grant = _respawn.Revoke(revoke);
                if (grant != null)
                {
                    RespawnEvent("revoke", grant, 0, "operator-revoked");
                }
            }

            if (_lastRespawnSweepMs == long.MinValue || now - _lastRespawnSweepMs >= RespawnSweepMilliseconds)
            {
                _lastRespawnSweepMs = now;
                foreach (var grant in _respawn.All())
                {
                    var reason = RespawnConfig.Enabled ? RespawnRules.Invalid(grant, Facts(BlockById(grant.Block), grant.Block)) : "respawn-sharing-off";
                    if (reason != null)
                    {
                        _respawn.Revoke(grant.Block);
                        RespawnEvent("revoke", grant, 0, reason);
                    }
                }
            }

            if (_respawnDirty || _lastRespawnReportMs == long.MinValue || now - _lastRespawnReportMs >= RespawnReportMilliseconds)
            {
                _lastRespawnReportMs = now;
                _respawnDirty = false;
                var points = new List<object>();
                foreach (var grant in _respawn.All())
                {
                    var point = new Dictionary<string, object>();
                    point["block"] = grant.Block.ToString(CultureInfo.InvariantCulture);
                    point["grid"] = grant.Grid.ToString(CultureInfo.InvariantCulture);
                    point["name"] = grant.Name;
                    point["grantor"] = grant.Grantor.ToString(CultureInfo.InvariantCulture);
                    point["grantorSteam"] = grant.GrantorSteam;
                    point["grantorFaction"] = grant.GrantorFactionTag;
                    point["factions"] = grant.Tags;
                    point["atUnixMs"] = grant.AtUnixMs;
                    points.Add(point);
                }

                var body = new Dictionary<string, object>();
                body["schema"] = CommandWorker.RespawnReportSchema;
                body["points"] = points;
                body["events"] = new List<object>(_respawnEvents.ToArray());
                _respawnEvents.Clear();
                _worker.SetRespawnReport(body);
                try
                {
                    _respawn.Save(_respawnPath);
                }
                catch (Exception error)
                {
                    _worker.Report("respawn-save-failed", "type", error.GetType().Name);
                }
            }
        }

        private void RespawnEvent(string kind, RespawnGrant grant, long player, string reason)
        {
            if (grant == null)
            {
                return;
            }

            var entry = new Dictionary<string, object>();
            entry["kind"] = kind;
            entry["block"] = grant.Block.ToString(CultureInfo.InvariantCulture);
            entry["grid"] = grant.Grid != 0 ? grant.Grid.ToString(CultureInfo.InvariantCulture) : string.Empty;
            entry["grantor"] = grant.Grantor != 0 ? grant.Grantor.ToString(CultureInfo.InvariantCulture) : string.Empty;
            entry["grantorSteam"] = grant.GrantorSteam ?? string.Empty;
            entry["player"] = player != 0 ? SteamOf(player) : string.Empty;
            entry["factions"] = grant.Tags;
            entry["reason"] = reason ?? string.Empty;
            entry["atUnixMs"] = UnixNowMs();
            if (_respawnEvents.Count < CommandWorker.MaxRespawnEvents)
            {
                _respawnEvents.Add(entry);
            }

            _respawnDirty = true;
            _worker.Report("respawn-" + kind, "block", (string)entry["block"], "reason", reason ?? string.Empty,
                "player", player.ToString(CultureInfo.InvariantCulture), "factions", string.Join(",", grant.Tags.ToArray()));
        }

        // ---- lab only (HEIMDALL_COMMANDS_LAB_INJECT) -------------------------------

        /// <summary>
        /// Scripted identities, factions, ownership and Custom Data edits for the live
        /// proof. A scripted edit calls the same handler a client's edit reaches, with
        /// the identity standing in for the network sender.
        /// </summary>
        internal void LabRespawn(string text)
        {
            var words = (text ?? string.Empty).Split(new[] { ' ' }, StringSplitOptions.RemoveEmptyEntries);
            if (words.Length == 0)
            {
                return;
            }

            var verb = words[0].ToLowerInvariant();
            var result = new List<string> { "verb", verb };
            switch (verb)
            {
                case "blocks":
                    var list = new List<string>();
                    foreach (var component in MyRespawnComponent.GetAllRespawns())
                    {
                        var block = component.Entity;
                        if (block != null && block.CubeGrid != null)
                        {
                            list.Add(block.EntityId.ToString(CultureInfo.InvariantCulture) + ":" + block.CubeGrid.BlocksCount.ToString(CultureInfo.InvariantCulture) +
                                     ":" + (block.IsFunctional ? "functional" : "not-functional") + ":" + block.OwnerId.ToString(CultureInfo.InvariantCulture));
                        }
                    }

                    result.Add("blocks");
                    result.Add(string.Join(",", list.ToArray()));
                    break;
                case "identity":
                    var created = MySession.Static.Players.CreateNewIdentity(words.Length > 2 ? words[2] : words[1], null, null, false, false);
                    _labIdentities[words[1]] = created.IdentityId;
                    result.Add("identity");
                    result.Add(created.IdentityId.ToString(CultureInfo.InvariantCulture));
                    break;
                case "faction":
                    var founder = _labIdentities[words[2]];
                    if (MySession.Static.Factions.TryGetFactionByTag(words[1], null) == null)
                    {
                        MyAPIGateway.Session.Factions.CreateFaction(founder, words[1], words[1] + " lab faction", string.Empty, string.Empty);
                    }

                    var faction = MySession.Static.Factions.TryGetFactionByTag(words[1], null);
                    for (var i = 3; i < words.Length && faction != null; i++)
                    {
                        var member = _labIdentities[words[i]];
                        if (FactionOf(member) != faction.FactionId)
                        {
                            MyAPIGateway.Session.Factions.SendJoinRequest(faction.FactionId, member);
                            MyAPIGateway.Session.Factions.AcceptJoin(faction.FactionId, member);
                        }
                    }

                    result.Add("faction");
                    result.Add(faction != null ? faction.FactionId.ToString(CultureInfo.InvariantCulture) : "pending");
                    break;
                case "leave":
                    var leaver = _labIdentities[words[1]];
                    var current = FactionOf(leaver);
                    if (current != 0)
                    {
                        MyAPIGateway.Session.Factions.KickMember(current, leaver);
                    }

                    result.Add("left");
                    result.Add(current.ToString(CultureInfo.InvariantCulture));
                    break;
                case "own":
                    var owned = BlockById(long.Parse(words[1], CultureInfo.InvariantCulture)) as MyCubeBlock;
                    owned.ChangeOwner(_labIdentities[words[2]], words.Length > 3 ? (MyOwnershipShareModeEnum)Enum.Parse(typeof(MyOwnershipShareModeEnum), words[3], true) : MyOwnershipShareModeEnum.None);
                    result.Add("owner");
                    result.Add(owned.OwnerId.ToString(CultureInfo.InvariantCulture));
                    break;
                case "edit":
                    var edited = BlockById(long.Parse(words[1], CultureInfo.InvariantCulture));
                    var data = string.Join(" ", words, 3, words.Length - 3).Replace("\\n", "\n");
                    edited.CustomData = data;
                    if (!string.Equals(words[2], "server", StringComparison.OrdinalIgnoreCase))
                    {
                        // A client's edit: the handler the network event reaches, with this identity as the sender.
                        OnSpawnBlockEdited(edited, _labIdentities[words[2]], 0);
                    }

                    result.Add("data");
                    result.Add(data.Replace("\n", "\\n"));
                    break;
                case "check":
                    var checkedId = long.Parse(words[1], CultureInfo.InvariantCulture);
                    var spawn = SpawnOf(checkedId);
                    var who = _labIdentities[words[2]];
                    result.Add("component");
                    result.Add(spawn != null ? "found" : "missing");
                    if (spawn != null)
                    {
                        result.Add("keen");
                        result.Add(LabCall(result, "keen", delegate
                        {
                            RespawnPatch.Bypass = true;
                            try
                            {
                                return spawn.CanPlayerSpawn(who, true);
                            }
                            finally
                            {
                                RespawnPatch.Bypass = false;
                            }
                        }));
                        result.Add("allowed");
                        result.Add(LabCall(result, "allowed", delegate { return spawn.CanPlayerSpawn(who, true); }));
                        result.Add("shared");
                        result.Add(LabCall(result, "shared", delegate { return SharedSpawnAllowed(spawn, who); }));
                    }

                    result.Add("listed");
                    result.Add(Listed(who, checkedId));
                    result.Add("grant");
                    result.Add(_respawn.Find(checkedId) != null ? "true" : "false");
                    break;
                case "use":
                    var usedSpawn = SpawnOf(long.Parse(words[1], CultureInfo.InvariantCulture));
                    var user = _labIdentities[words[2]];
                    result.Add("used");
                    result.Add(LabCall(result, "use", delegate
                    {
                        OnRespawnAt(usedSpawn, user);
                        return usedSpawn != null;
                    }));
                    break;
                default:
                    result.Add("error");
                    result.Add("unknown-verb");
                    break;
            }

            result.AddRange(_labErrors);
            _labErrors.Clear();
            _worker.Report("lab-respawn", result.ToArray());
        }

        /// <summary>Is the block in Keen's own respawn list for this identity (the respawn screen's source)?</summary>
        private static string Listed(long identity, long block)
        {
            try
            {
                var method = typeof(MySpaceRespawnComponent).GetMethod("GetAvailableRespawnPoints", BindingFlags.Static | BindingFlags.Public | BindingFlags.NonPublic);
                var token = method.Invoke(null, new object[] { (long?)identity, true, true });
                var listField = token.GetType().GetField("List", BindingFlags.Instance | BindingFlags.Public | BindingFlags.NonPublic);
                var found = false;
                var items = listField != null ? listField.GetValue(token) as IEnumerable : null;
                if (items != null)
                {
                    foreach (var item in items)
                    {
                        // Items are MySpaceRespawnComponent.MyRespawnPointInfo records; the
                        // first long field is the spawn block's entity ID (then its grid's).
                        if (item == null)
                        {
                            continue;
                        }

                        foreach (var field in item.GetType().GetFields(BindingFlags.Instance | BindingFlags.Public | BindingFlags.NonPublic))
                        {
                            if (field.FieldType == typeof(long) && (long)field.GetValue(item) == block)
                            {
                                found = true;
                            }
                        }
                    }
                }

                var disposable = token as IDisposable;
                if (disposable != null)
                {
                    disposable.Dispose();
                }

                return found ? "true" : "false";
            }
            catch (Exception error)
            {
                return "unknown:" + error.GetType().Name;
            }
        }
    }
}
