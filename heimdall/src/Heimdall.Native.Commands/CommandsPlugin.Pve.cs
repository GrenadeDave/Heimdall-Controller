using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Globalization;
using System.Linq;
using System.Reflection;
using System.Threading;
using Sandbox.Common.ObjectBuilders;
using Sandbox.Game.Entities;
using Sandbox.Game.Entities.Blocks;
using Sandbox.Game.Entities.Character;
using Sandbox.Game.Entities.Cube;
using Sandbox.Game.Weapons;
using Sandbox.Game.World;
using Sandbox.ModAPI;
using VRage;
using VRage.Game;
using VRage.Game.Entity;
using VRage.Game.ModAPI;
using VRage.Game.ModAPI.Interfaces;
using VRage.ModAPI;
using VRage.ObjectBuilders;
using VRage.Utils;
using VRageMath;

namespace Heimdall.Native.Commands
{
    /// <summary>
    /// L5-10 on the game server: PvE protection (COMMANDS.md section 18).
    /// <list type="bullet">
    /// <item>A BeforeDamage handler (priority <see cref="PveDamagePriority"/>) zeroes a hit when
    /// the attacker and the target belong to two different players, not in one faction,
    /// and the target is in PvE. Attribution: a block → its owner (else its grid's);
    /// a grid → its big owner; a character → its identity; a hand tool or gun → its
    /// holder; a missile → its launcher (Keen passes the launcher's entity).</item>
    /// <item>A postfix on <c>MyLargeTurretTargetingSystem.IsValidTarget</c> (PvePatch) keeps
    /// a player's turret from picking another player's character or grid in PvE.</item>
    /// <item>Slot <see cref="PveStatusSlot"/> answers whether a position is in PvE, for the
    /// panel's badge.</item>
    /// </list>
    /// Off until the operator's <c>pve</c> setting turns a scope on.
    /// </summary>
    public sealed partial class CommandsPlugin
    {
        /// <summary>After Destination's parked-character handler (0). Both only zero a hit, so the order changes nothing.</summary>
        public const int PveDamagePriority = 10;

        /// <summary><c>Func&lt;double, double, double, string&gt;</c>: off, cluster, node or zone:&lt;id&gt;.</summary>
        public const string PveStatusSlot = "heimdall.pve.v1.status";

        private const int PveStatsMilliseconds = 30000;

        private static bool _pveHooked;
        private static volatile PveSettings _pve = PveSettings.Off;
        private static readonly PveStats PveCounters = new PveStats();
        private static PveIdentityCache _pveCache;
        private static readonly HashSet<long> LabPlayers = new HashSet<long>();

        private Func<double, double, double, string> _pveStatus;
        private PveSettings _pveReported;
        private string _pvePatch = "not-installed";
        private string _pveBuildPatch = "not-installed";
        private long _lastPveStatsMs = long.MinValue;

        private void InstallPve()
        {
            _pveCache = new PveIdentityCache(new KeenPveFacts());
            _pveStatus = PveStatus;
            AppDomain.CurrentDomain.SetData(PveStatusSlot, _pveStatus);
        }

        private void UninstallPve()
        {
            var domain = AppDomain.CurrentDomain;
            if (_pveStatus != null && ReferenceEquals(domain.GetData(PveStatusSlot), _pveStatus))
            {
                domain.SetData(PveStatusSlot, null);
            }

            _pveStatus = null;
            _pve = PveSettings.Off;
        }

        /// <summary>Once per process: Keen has no way to unregister a damage handler.</summary>
        private void HookPve(MySession session)
        {
            if (session == null || session.Factions == null || session.Players == null)
            {
                return;
            }

            session.Factions.FactionStateChanged += OnPveFactionChanged;
            session.Factions.FactionCreated += OnPveFactionCreated;
            session.Players.PlayersChanged += OnPvePlayersChanged;
            if (_pveHooked || MyAPIGateway.Session == null || MyAPIGateway.Session.DamageSystem == null)
            {
                return;
            }

            _pveHooked = true;
            MyAPIGateway.Session.DamageSystem.RegisterBeforeDamageHandler(PveDamagePriority, PveBeforeDamage);
            _worker.Report("pve-hook", "state", "installed", "priority", PveDamagePriority.ToString(CultureInfo.InvariantCulture));
        }

        private void UnhookPve(MySession session)
        {
            if (session == null || session.Factions == null || session.Players == null)
            {
                return;
            }

            session.Factions.FactionStateChanged -= OnPveFactionChanged;
            session.Factions.FactionCreated -= OnPveFactionCreated;
            session.Players.PlayersChanged -= OnPvePlayersChanged;
        }

        private static void OnPveFactionChanged(MyFactionStateChange change, long fromFaction, long toFaction, long playerId, long senderId)
        {
            InvalidatePve();
        }

        private static void OnPveFactionCreated(long faction)
        {
            InvalidatePve();
        }

        private static void OnPvePlayersChanged(bool added, MyPlayer.PlayerId player)
        {
            InvalidatePve();
        }

        private static void InvalidatePve()
        {
            var cache = _pveCache;
            if (cache != null)
            {
                cache.Invalidate();
            }
        }

        /// <summary>On the tick: pick up a new setting, report it once, and report the handler's cost.</summary>
        private void PveTick()
        {
            var settings = _worker.Settings.Pve ?? PveSettings.Off;
            if (!ReferenceEquals(settings, _pveReported))
            {
                var before = _pveReported == null ? "none" : _pveReported.Describe();
                _pveReported = settings;
                _pve = settings;
                InvalidatePve();
                if (before != settings.Describe())
                {
                    _worker.Report("pve-config", "from", before, "to", settings.Describe(), "turretPatch", _pvePatch);
                }
            }

            if (_pveLabHits.Count > 0)
            {
                PveLabTick();
            }

            var now = NowMs();
            if (_lastPveStatsMs == long.MinValue)
            {
                _lastPveStatsMs = now;
            }

            if (now - _lastPveStatsMs >= PveStatsMilliseconds)
            {
                _lastPveStatsMs = now;
                if (PveCounters.Hits > 0)
                {
                    var fields = new List<string>(PveCounters.Snapshot(true));
                    fields.Add("cacheMisses");
                    fields.Add(_pveCache != null ? _pveCache.TakeMisses().ToString(CultureInfo.InvariantCulture) : "0");
                    _worker.Report("pve-stats", fields.ToArray());
                }
            }
        }

        private sealed class PveLabHit
        {
            public IMyDestroyableObject Target;
            public float Before;
            public int Frames;
            public long Blocked;
        }

        private readonly List<PveLabHit> _pveLabHits = new List<PveLabHit>();

        /// <summary>Lab only: report a scripted hit's result three frames later.</summary>
        private void PveLabTick()
        {
            for (var i = _pveLabHits.Count - 1; i >= 0; i--)
            {
                var hit = _pveLabHits[i];
                if (++hit.Frames < 3)
                {
                    continue;
                }

                _pveLabHits.RemoveAt(i);
                _worker.Report("lab-pve", "verb", "hit", "before", hit.Before.ToString("0.###", CultureInfo.InvariantCulture),
                    "after", hit.Target.Integrity.ToString("0.###", CultureInfo.InvariantCulture), "blocked", hit.Blocked.ToString(CultureInfo.InvariantCulture));
            }
        }

        private string PveStatus(double x, double y, double z)
        {
            var settings = _pve;
            var where = settings.Where(x, y, z);
            return where == null ? "off" : where == "cluster" || where == "node" ? where : "zone:" + where;
        }

        // ---- the handler (any thread Keen calls it on) ----------------------------

        private static void PveBeforeDamage(object target, ref MyDamageInformation info)
        {
            var settings = _pve;
            if (!settings.Any || info.Amount <= 0 || info.AttackerId == 0)
            {
                // Off, nothing to stop, or no attacker (falls, meteors, voxels, the environment).
                return;
            }

            var start = Stopwatch.GetTimestamp();
            var resolved = false;
            var blocked = false;
            try
            {
                if (PveRules.UntouchedType(info.Type.String))
                {
                    return;
                }

                Vector3D position;
                var victims = TargetOwners(target, out position);
                if (victims.Count == 0)
                {
                    return;
                }

                var attackers = AttackerOwners(info.AttackerId, victims);
                resolved = true;
                var cache = _pveCache;
                var now = PveNowMs();
                if (cache != null && PveRules.ProtectsAny(attackers, victims, cache, now) && settings.Where(position.X, position.Y, position.Z) != null)
                {
                    info.Amount = 0;
                    blocked = true;
                }
            }
            catch (Exception)
            {
                // Never break the damage system; an error leaves the hit vanilla.
            }
            finally
            {
                PveCounters.Add(Stopwatch.GetTimestamp() - start, resolved, blocked);
            }
        }

        /// <summary>
        /// L9-01: the identities behind what is hit, and where; empty for anything owned
        /// by no one. A functional block counts its own owner (before: the grid's
        /// BigOwners[0], even for a block with its own owner). L5-15: a block with no
        /// owner (armor, Nobody) is its builder's while the builder still owns a block on
        /// that grid, else every big owner's (<see cref="PveRules.UnownedBlockIdentities"/>).
        /// </summary>
        private static List<long> TargetOwners(object target, out Vector3D position)
        {
            position = Vector3D.Zero;
            var owners = new List<long>(4);
            var slim = target as IMySlimBlock;
            if (slim != null)
            {
                var grid = slim.CubeGrid as MyCubeGrid;
                if (grid == null)
                {
                    return owners;
                }

                position = grid.GridIntegerToWorld(slim.Position);
                if (slim.OwnerId != 0)
                {
                    owners.Add(slim.OwnerId);
                    return owners;
                }

                return PveRules.UnownedBlockIdentities(slim.BuiltBy, grid.SmallOwners, grid.BigOwners);
            }

            var character = target as MyCharacter;
            if (character != null)
            {
                position = character.PositionComp.GetPosition();
                PveRules.AddIdentity(owners, character.GetPlayerIdentityId());
                return owners;
            }

            var whole = target as MyCubeGrid;
            if (whole != null)
            {
                position = whole.PositionComp.GetPosition();
                AddGridOwners(owners, whole);
            }

            return owners;
        }

        private static void AddGridOwners(List<long> into, MyCubeGrid grid)
        {
            if (grid == null)
            {
                return;
            }

            var big = grid.BigOwners;
            if (big != null)
            {
                for (var i = 0; i < big.Count; i++)
                {
                    PveRules.AddIdentity(into, big[i]);
                }
            }

        }

        /// <summary>
        /// L9-01: the identity behind an attacker, as a list for
        /// <see cref="PveRules.ProtectsAny"/>. A grid or block that resolves to no one
        /// (set to Nobody, armor only) is <see cref="PveRules.UnownedWeapon"/>, no
        /// longer fair game; anything else unresolved (voxels, meteors) is empty and
        /// stays vanilla. L5-15: a weapon owned by one of <paramref name="victims"/> (or by
        /// no one) also weighs who built it (<see cref="PveRules.WeaponIdentities"/>).
        /// </summary>
        internal static List<long> AttackerOwners(long attackerId, IList<long> victims)
        {
            var owners = new List<long>(1);
            MyEntity entity;
            if (!MyEntities.TryGetEntityById(attackerId, out entity, true) || entity == null)
            {
                // Some paths pass an identity, not an entity.
                if (MySession.Static != null && MySession.Static.Players.TryGetIdentity(attackerId) != null)
                {
                    owners.Add(attackerId);
                }

                return owners;
            }

            var owner = EntityOwner(entity);
            var weapon = WeaponEntity(entity);
            if (!(weapon is MyCubeBlock || weapon is MyCubeGrid || entity is MyMissile))
            {
                if (owner != 0)
                {
                    owners.Add(owner);
                }

                return owners;
            }

            // Builders only matter when the owner is a victim or no one (rare: own hits).
            var builders = owner == 0 || (victims != null && victims.Contains(owner)) ? WeaponBuilders(weapon) : null;
            return PveRules.WeaponIdentities(owner, builders, victims);
        }

        /// <summary>A missile's launcher (a block or grid), else the entity itself.</summary>
        private static MyEntity WeaponEntity(MyEntity entity)
        {
            var missile = entity as MyMissile;
            MyEntity launcher;
            if (missile != null && missile.LauncherId != 0 && MyEntities.TryGetEntityById(missile.LauncherId, out launcher, true) && launcher != null && !(launcher is MyMissile))
            {
                return launcher;
            }

            return entity;
        }

        private static readonly PveBuilderCache PveBuilders = new PveBuilderCache();

        /// <summary>
        /// L5-15: who built a weapon: a block's builder; a grid's main builders (most
        /// blocks, cached 10 s). Empty when unknown; a failed count (the grid changed under
        /// us on another thread) is empty too, which leaves the owner rule.
        /// </summary>
        private static long[] WeaponBuilders(MyEntity weapon)
        {
            var block = weapon as MyCubeBlock;
            if (block != null)
            {
                return block.BuiltBy != 0 ? new[] { block.BuiltBy } : new long[0];
            }

            var grid = weapon as MyCubeGrid;
            if (grid == null)
            {
                return new long[0];
            }

            return PveBuilders.Get(grid.EntityId, PveNowMs(), () =>
            {
                try
                {
                    var built = new List<long>(grid.BlocksCount);
                    foreach (var slim in grid.CubeBlocks)
                    {
                        built.Add(slim.BuiltBy);
                    }

                    return PveRules.MainBuilders(built);
                }
                catch (Exception)
                {
                    return new long[0];
                }
            });
        }

        internal static long EntityOwner(MyEntity entity)
        {
            var block = entity as MyCubeBlock;
            if (block != null)
            {
                return block.OwnerId != 0 ? block.OwnerId : GridOwner(block.CubeGrid);
            }

            var grid = entity as MyCubeGrid;
            if (grid != null)
            {
                return GridOwner(grid);
            }

            var character = entity as MyCharacter;
            if (character != null)
            {
                return character.GetPlayerIdentityId();
            }

            var held = entity as IMyHandheldGunObject<MyDeviceBase>;
            if (held != null)
            {
                return held.OwnerIdentityId;
            }

            var missile = entity as MyMissile;
            if (missile != null)
            {
                MyEntity launcher;
                if (missile.LauncherId != 0 && MyEntities.TryGetEntityById(missile.LauncherId, out launcher, true) && launcher != null && !(launcher is MyMissile))
                {
                    return EntityOwner(launcher);
                }

                return missile.Owner;
            }

            return 0;
        }

        private static long PveNowMs()
        {
            return Stopwatch.GetTimestamp() / (Stopwatch.Frequency / 1000);
        }

        private static long GridOwner(MyCubeGrid grid)
        {
            if (grid == null)
            {
                return 0;
            }

            var owners = grid.BigOwners;
            return owners != null && owners.Count > 0 ? owners[0] : 0;
        }

        /// <summary>The turret postfix: may a turret owned by <paramref name="turretOwner"/> pick <paramref name="target"/>?</summary>
        internal static bool PveTurretAllows(long turretOwner, MyEntity target)
        {
            var settings = _pve;
            if (!settings.Any || !settings.TurretFilter || target == null || turretOwner == 0)
            {
                return true;
            }

            var refused = false;
            try
            {
                // L9-01: every owner of a target grid, not only BigOwners[0].
                var victims = new List<long>(4);
                PveRules.AddIdentity(victims, EntityOwner(target));
                AddGridOwners(victims, target as MyCubeGrid);
                var cache = _pveCache;
                if (victims.Count > 0 && cache != null && PveRules.ProtectsAny(new[] { turretOwner }, victims, cache, PveNowMs()))
                {
                    var position = target.PositionComp.GetPosition();
                    refused = settings.Where(position.X, position.Y, position.Z) != null;
                }
            }
            catch (Exception)
            {
                refused = false;
            }

            PveCounters.AddTurret(refused);
            return !refused;
        }

        // ---- L5-15b (L9-03 #2): no building onto another player's grid in PvE ------

        private static readonly NoticeLimiter PveBuildNotices = new NoticeLimiter();
        /// <summary>Lab only: scripted Steam IDs for lab identities (they have no real one).</summary>
        private static readonly Dictionary<ulong, long> LabSteam = new Dictionary<ulong, long>();
        /// <summary>Lab only: every decision is counted (refused, allowed), so a run can read them.</summary>
        internal static long PveBuildRefusals;
        internal static long PveBuildAllowed;

        /// <summary>
        /// The build prefixes' decision (game thread, inside Keen's event handler). The
        /// requester is the event's network sender, never the request's own fields. Allowed:
        /// PvE off; a request raised by the server itself (scripts, mods, the lab without a
        /// sender); a Keen admin; outside PvE scope; and any grid that isn't another
        /// player's (<see cref="PveRules.BuildRefused"/>). Any error allows it (vanilla).
        /// </summary>
        internal static bool PveBuildAllows(MyCubeGrid grid, string how)
        {
            return PveBuildAllows(grid, how, 0);
        }

        /// <summary>
        /// <paramref name="serverIdentity"/>: when the request has no network sender (the server
        /// itself, e.g. a ship welder building a projection), the identity the server's own
        /// call names; 0 leaves such a request allowed, as before.
        /// </summary>
        internal static bool PveBuildAllows(MyCubeGrid grid, string how, long serverIdentity)
        {
            var settings = _pve;
            if (!settings.Any || grid == null)
            {
                return true;
            }

            try
            {
                var context = VRage.Network.MyEventContext.Current;
                var fromClient = context.IsValid && !context.IsLocallyInvoked;
                if (!fromClient && serverIdentity == 0)
                {
                    return true;
                }

                var session = MySession.Static;
                ulong steam;
                long requester;
                if (fromClient)
                {
                    steam = context.Sender.Value;
                    requester = IdentityOfSteam(steam);
                }
                else
                {
                    // L5-16: a ship welder (no sender): the server named the welder's builder.
                    requester = serverIdentity;
                    steam = session != null ? session.Players.TryGetSteamId(requester) : 0;
                }

                // Live finding (L5-15 re-run): in an OFFLINE-mode world Keen's GetUserPromoteLevel
                // answers Owner for every Steam ID, so IsUserAdmin exempted everyone. Only a real
                // promotion on an online world exempts a player.
                if (steam != 0 && session != null && session.OnlineMode != MyOnlineModeEnum.OFFLINE && session.IsUserAdmin(steam))
                {
                    Interlocked.Increment(ref PveBuildAllowed);
                    return true;
                }

                var cache = _pveCache;
                var position = grid.PositionComp.GetPosition();
                // L5-16: an all-armor base (no owner) counts its main builders, as for merges.
                if (cache == null || !PveRules.BuildRefused(requester, GridIdentities(grid), cache, PveNowMs()) ||
                    settings.Where(position.X, position.Y, position.Z) == null)
                {
                    Interlocked.Increment(ref PveBuildAllowed);
                    return true;
                }

                Interlocked.Increment(ref PveBuildRefusals);
                var plugin = Instance;
                int held;
                if (plugin != null && plugin._worker != null && PveBuildNotices.Due(steam != 0 ? steam : (ulong)requester, PveNowMs(), out held))
                {
                    plugin._worker.Report("pve-build-refused", "player", steam.ToString(CultureInfo.InvariantCulture),
                        "identity", requester.ToString(CultureInfo.InvariantCulture), "grid", grid.EntityId.ToString(CultureInfo.InvariantCulture),
                        "owner", GridOwner(grid).ToString(CultureInfo.InvariantCulture), "how", how, "heldBack", held.ToString(CultureInfo.InvariantCulture));
                    if (steam != 0)
                    {
                        plugin._worker.QueueReply(steam, null, "PvE area: you can't build on another player's grid unless you share a faction.");
                    }
                }

                return false;
            }
            catch (Exception)
            {
                return true;
            }
        }

        private static readonly NoticeLimiter PveMergeNotices = new NoticeLimiter();
        internal static long PveMergeRefusals;
        internal static long PveMergeAllowed;

        /// <summary>
        /// L5-15c: the merge prefixes' decision. A merge has no sender (a merge block merges on
        /// the server's update; a placed static grid merges after it is spawned), so it is
        /// decided by the two grids: <see cref="PveMerge.Refused"/>, when either grid is in
        /// PvE. The players on both sides are told (at most once per 10 s per grid pair).
        /// Any error allows it (vanilla).
        /// </summary>
        internal static bool PveMergeAllows(MyCubeGrid target, MyCubeGrid other, string how)
        {
            var settings = _pve;
            if (!settings.Any || target == null || other == null)
            {
                return true;
            }

            try
            {
                var cache = _pveCache;
                var a = target.PositionComp.GetPosition();
                var b = other.PositionComp.GetPosition();
                var now = PveNowMs();
                if (cache == null || (settings.Where(a.X, a.Y, a.Z) == null && settings.Where(b.X, b.Y, b.Z) == null) ||
                    !PveMerge.Refused(MergeIdentities(target), MergeIdentities(other), cache, now))
                {
                    Interlocked.Increment(ref PveMergeAllowed);
                    return true;
                }

                Interlocked.Increment(ref PveMergeRefusals);
                int held;
                var plugin = Instance;
                if (plugin != null && plugin._worker != null && PveMergeNotices.Due((ulong)(target.EntityId ^ other.EntityId), now, out held))
                {
                    plugin._worker.Report("pve-merge-refused", "how", how, "grid", target.EntityId.ToString(CultureInfo.InvariantCulture),
                        "other", other.EntityId.ToString(CultureInfo.InvariantCulture), "owners", Join(MergeIdentities(target)),
                        "otherOwners", Join(MergeIdentities(other)), "heldBack", held.ToString(CultureInfo.InvariantCulture));
                    var players = MySession.Static != null ? MySession.Static.Players : null;
                    var told = new HashSet<ulong>();
                    foreach (var identity in MergeIdentities(target).Concat(MergeIdentities(other)))
                    {
                        var steam = players != null ? players.TryGetSteamId(identity) : 0;
                        if (steam != 0 && told.Add(steam))
                        {
                            plugin._worker.QueueReply(steam, null, "PvE area: grids of players in different factions can't merge.");
                        }
                    }
                }

                return false;
            }
            catch (Exception)
            {
                return true;
            }
        }

        /// <summary>
        /// L9-04: for merges, every owner of a block on the grid (BigOwners and SmallOwners);
        /// its main builders when no one owns any block.
        /// </summary>
        private static List<long> MergeIdentities(MyCubeGrid grid)
        {
            var owners = new List<long>(4);
            AddGridOwners(owners, grid);
            var small = grid != null ? grid.SmallOwners : null;
            if (small != null)
            {
                for (var i = 0; i < small.Count; i++)
                {
                    PveRules.AddIdentity(owners, small[i]);
                }
            }

            if (owners.Count == 0)
            {
                owners.AddRange(WeaponBuilders(grid));
            }

            return owners;
        }

        /// <summary>A grid's main owners; its main builders when no one owns it (a lone armor block).</summary>
        private static List<long> GridIdentities(MyCubeGrid grid)
        {
            var owners = new List<long>(2);
            AddGridOwners(owners, grid);
            if (owners.Count == 0)
            {
                owners.AddRange(WeaponBuilders(grid));
            }

            return owners;
        }

        private static long IdentityOfSteam(ulong steam)
        {
            lock (LabSteam)
            {
                long lab;
                if (LabSteam.TryGetValue(steam, out lab))
                {
                    return lab;
                }
            }

            var players = MySession.Static != null ? MySession.Static.Players : null;
            return players != null ? players.TryGetIdentityId(steam) : 0;
        }

        /// <summary>Keen's players and factions. Lab identities can be marked as players (lab only).</summary>
        private sealed class KeenPveFacts : IPveFacts
        {
            public bool IsPlayer(long identity)
            {
                lock (LabPlayers)
                {
                    if (LabPlayers.Contains(identity))
                    {
                        return true;
                    }
                }

                var players = MySession.Static != null ? MySession.Static.Players : null;
                return players != null && !players.IdentityIsNpc(identity) && players.TryGetSteamId(identity) != 0;
            }

            public long FactionOf(long identity)
            {
                var faction = MySession.Static != null && MySession.Static.Factions != null ? MySession.Static.Factions.TryGetPlayerFaction(identity) : null;
                return faction != null ? faction.FactionId : 0;
            }
        }

        // ---- lab verbs (HEIMDALL_COMMANDS_LAB_INJECT only) -------------------------

        internal void LabPve(string text)
        {
            var words = (text ?? string.Empty).Split(new[] { ' ' }, StringSplitOptions.RemoveEmptyEntries);
            var result = new List<string> { "verb", words.Length > 0 ? words[0] : string.Empty };
            try
            {
                switch (words.Length > 0 ? words[0] : string.Empty)
                {
                    case "player":
                    {
                        // player <labIdentity> on|off: count a scripted identity as a player.
                        var identity = _labIdentities[words[1]];
                        lock (LabPlayers)
                        {
                            if (words.Length > 2 && words[2] == "off")
                            {
                                LabPlayers.Remove(identity);
                            }
                            else
                            {
                                LabPlayers.Add(identity);
                            }
                        }

                        InvalidatePve();
                        result.Add("identity");
                        result.Add(identity.ToString(CultureInfo.InvariantCulture));
                        break;
                    }
                    case "spawn":
                    {
                        // spawn <name> <labIdentity|npc> <x> <y> <z> <plain|turret|grinder|warhead> [static]
                        //   [armorBy=<labIdentity>] [extra=<labIdentity>:<count>] (L5-15)
                        var owner = words[2] == "npc" ? 0 : _labIdentities[words[2]];
                        var armorBy = owner;
                        long extraOwner = 0;
                        var extraCount = 0;
                        var isStatic = false;
                        for (var i = 7; i < words.Length; i++)
                        {
                            if (words[i] == "static")
                            {
                                isStatic = true;
                            }
                            else if (words[i].StartsWith("armorBy=", StringComparison.Ordinal))
                            {
                                armorBy = _labIdentities[words[i].Substring(8)];
                            }
                            else if (words[i].StartsWith("extra=", StringComparison.Ordinal))
                            {
                                var parts = words[i].Substring(6).Split(':');
                                extraOwner = _labIdentities[parts[0]];
                                extraCount = int.Parse(parts[1], CultureInfo.InvariantCulture);
                            }
                        }

                        var grid = SpawnLabGrid(words[1], owner, Number(words[3]), Number(words[4]), Number(words[5]), words[6], isStatic, armorBy, extraOwner, extraCount);
                        result.Add("grid");
                        result.Add(grid.EntityId.ToString(CultureInfo.InvariantCulture));
                        result.Add("owner");
                        result.Add(GridOwner(grid).ToString(CultureInfo.InvariantCulture));
                        result.Add("blocks");
                        result.Add(grid.BlocksCount.ToString(CultureInfo.InvariantCulture));
                        var fats = new List<string>();
                        foreach (var fat in grid.GetFatBlocks())
                        {
                            fats.Add(fat.BlockDefinition.Id.TypeId.ToString().Replace("MyObjectBuilder_", string.Empty) + ":" + fat.EntityId.ToString(CultureInfo.InvariantCulture));
                        }

                        result.Add("fat");
                        result.Add(string.Join(",", fats.ToArray()));
                        break;
                    }
                    case "parked":
                    {
                        // parked <character>: put it in Destination's parked set and register Destination's
                        // own handler (reflection into the loaded plugin; lab only), so both handlers run.
                        var id = long.Parse(words[1], CultureInfo.InvariantCulture);
                        object destination = null;
                        foreach (var plugin in VRage.Plugins.MyPlugins.Plugins)
                        {
                            if (plugin != null && plugin.GetType().FullName == "Heimdall.Native.Destination.DestinationPlugin")
                            {
                                destination = plugin;
                            }
                        }

                        if (destination == null)
                        {
                            result.Add("destination");
                            result.Add("not-loaded");
                            break;
                        }

                        const BindingFlags Hidden = BindingFlags.NonPublic | BindingFlags.Static | BindingFlags.Instance;
                        var parkedSet = (HashSet<long>)destination.GetType().GetField("Parked", Hidden).GetValue(null);
                        lock (parkedSet)
                        {
                            parkedSet.Add(id);
                        }

                        destination.GetType().GetMethod("HookParkedDamage", Hidden).Invoke(destination, null);
                        result.Add("destination");
                        result.Add("hooked");
                        result.Add("parked");
                        result.Add(id.ToString(CultureInfo.InvariantCulture));
                        break;
                    }
                    case "character":
                    {
                        // character <labIdentity> <x> <y> <z>
                        var identity = _labIdentities[words[1]];
                        var builder = new MyObjectBuilder_Character
                        {
                            CharacterModel = "Default_Astronaut",
                            SubtypeName = "Default_Astronaut",
                            OwningPlayerIdentityId = identity,
                            PersistentFlags = MyPersistentEntityFlags2.InScene | MyPersistentEntityFlags2.Enabled,
                            PositionAndOrientation = new MyPositionAndOrientation(new Vector3D(Number(words[2]), Number(words[3]), Number(words[4])), Vector3.Forward, Vector3.Up),
                            DisplayName = words[1]
                        };
                        var entity = MyAPIGateway.Entities.CreateFromObjectBuilderAndAdd(builder) as MyCharacter;
                        result.Add("character");
                        result.Add(entity != null ? entity.EntityId.ToString(CultureInfo.InvariantCulture) : "none");
                        result.Add("identity");
                        result.Add(entity != null ? entity.GetPlayerIdentityId().ToString(CultureInfo.InvariantCulture) : "0");
                        break;
                    }
                    case "hit":
                    {
                        // hit <targetEntity> <attackerEntity> <damageType> <amount>: Keen's own DoDamage, so the damage system and every handler run.
                        var targetId = long.Parse(words[1], CultureInfo.InvariantCulture);
                        var destroyable = Destroyable(targetId);
                        var before = destroyable.Integrity;
                        var blockedBefore = PveCounters.Blocked;
                        destroyable.DoDamage((float)Number(words[4]), MyStringHash.GetOrCompute(words[3]), true, null, long.Parse(words[2], CultureInfo.InvariantCulture));
                        // A block's integrity changes a frame later (Keen applies grid damage on its update): read it then.
                        result[1] = "hit-sent";
                        _pveLabHits.Add(new PveLabHit { Target = destroyable, Before = before, Frames = 0, Blocked = PveCounters.Blocked - blockedBefore });
                        break;
                    }
                    case "storm":
                    {
                        // storm <hits> <amount> <targetGrid> <attacker>...: a scripted firefight on one grid's blocks.
                        var hits = int.Parse(words[1], CultureInfo.InvariantCulture);
                        var amount = (float)Number(words[2]);
                        var grid = (MyCubeGrid)MyEntities.GetEntityById(long.Parse(words[3], CultureInfo.InvariantCulture));
                        var attackers = new List<long>();
                        for (var i = 4; i < words.Length; i++)
                        {
                            attackers.Add(long.Parse(words[i], CultureInfo.InvariantCulture));
                        }

                        var blocks = new List<MySlimBlock>(grid.GetBlocks());
                        var types = new[] { MyDamageType.Bullet, MyDamageType.Rocket, MyDamageType.Explosion, MyDamageType.Grind, MyDamageType.Deformation };
                        var blockedBefore = PveCounters.Blocked;
                        var perAttacker = new long[attackers.Count];
                        var watch = Stopwatch.StartNew();
                        for (var i = 0; i < hits; i++)
                        {
                            var block = blocks[i % blocks.Count];
                            var mark = PveCounters.Blocked;
                            ((IMyDestroyableObject)block).DoDamage(amount, types[i % types.Length], true, null, attackers[i % attackers.Count]);
                            perAttacker[i % attackers.Count] += PveCounters.Blocked - mark;
                        }

                        watch.Stop();
                        var split = new List<string>();
                        foreach (var count in perAttacker)
                        {
                            split.Add(count.ToString(CultureInfo.InvariantCulture));
                        }

                        result.Add("blockedPerAttacker");
                        result.Add(string.Join(",", split.ToArray()));
                        result.Add("hits");
                        result.Add(hits.ToString(CultureInfo.InvariantCulture));
                        result.Add("elapsedMs");
                        result.Add(watch.Elapsed.TotalMilliseconds.ToString("0.###", CultureInfo.InvariantCulture));
                        result.Add("blocked");
                        result.Add((PveCounters.Blocked - blockedBefore).ToString(CultureInfo.InvariantCulture));
                        break;
                    }
                    case "integrity":
                    {
                        // integrity <grid>: the sum over its blocks and how many are left.
                        var grid = MyEntities.GetEntityById(long.Parse(words[1], CultureInfo.InvariantCulture)) as MyCubeGrid;
                        double sum = 0;
                        var count = 0;
                        if (grid != null && !grid.Closed && !grid.MarkedForClose)
                        {
                            foreach (var block in grid.GetBlocks())
                            {
                                sum += block.Integrity;
                                count++;
                            }
                        }

                        result.Add("integrity");
                        result.Add(sum.ToString("0.###", CultureInfo.InvariantCulture));
                        result.Add("blocks");
                        result.Add(count.ToString(CultureInfo.InvariantCulture));
                        break;
                    }
                    case "velocity":
                    {
                        var entity = MyEntities.GetEntityById(long.Parse(words[1], CultureInfo.InvariantCulture));
                        entity.Physics.LinearVelocity = new Vector3(Number(words[2]), Number(words[3]), Number(words[4]));
                        result.Add("speed");
                        result.Add(entity.Physics.LinearVelocity.Length().ToString("0.##", CultureInfo.InvariantCulture));
                        break;
                    }
                    case "detonate":
                    {
                        var warhead = MyEntities.GetEntityById(long.Parse(words[1], CultureInfo.InvariantCulture)) as IMyWarhead;
                        warhead.Detonate();
                        result.Add("detonated");
                        result.Add("true");
                        break;
                    }
                    case "turret":
                    {
                        // turret <turretBlock> <targetEntity>: Keen's own target test, with the PvE postfix in place.
                        var turret = MyEntities.GetEntityById(long.Parse(words[1], CultureInfo.InvariantCulture)) as MyLargeTurretBase;
                        var target = MyEntities.GetEntityById(long.Parse(words[2], CultureInfo.InvariantCulture));
                        var field = typeof(MyLargeTurretBase).GetField("m_targetingSystem", BindingFlags.Instance | BindingFlags.NonPublic);
                        var system = field != null ? field.GetValue(turret) as MyLargeTurretTargetingSystem : null;
                        result.Add("valid");
                        result.Add(system == null ? "no-system" : system.IsValidTarget(target) ? "true" : "false");
                        // What the PvE postfix does to a yes from Keen (Keen's own answer also weighs power, range and relations).
                        var yes = true;
                        if (system != null)
                        {
                            PvePatch.IsValidTargetPostfix(system, target, ref yes);
                        }

                        result.Add("pveOnYes");
                        result.Add(yes ? "true" : "false");
                        break;
                    }
                    case "who":
                    {
                        // who <entity>: the identity the handler attributes it to, and what the cache says.
                        var entity = MyEntities.GetEntityById(long.Parse(words[1], CultureInfo.InvariantCulture));
                        var owner = entity != null ? EntityOwner(entity) : 0;
                        var fact = _pveCache != null ? _pveCache.Get(owner, PveNowMs()) : new KeyValuePair<bool, long>(false, 0);
                        result.Add("owner");
                        result.Add(owner.ToString(CultureInfo.InvariantCulture));
                        result.Add("player");
                        result.Add(fact.Key ? "true" : "false");
                        result.Add("faction");
                        result.Add(fact.Value.ToString(CultureInfo.InvariantCulture));
                        break;
                    }
                    case "build":
                    {
                        // build <grid> <labIdentity> <x> <y> <z>: Keen's own BuildBlocksRequest for one
                        // armor block at grid cell (x,y,z), raised as a client event from that identity
                        // (a scripted Steam ID, MyEventContext.Set), so the PvE build prefix decides it.
                        var grid = (MyCubeGrid)MyEntities.GetEntityById(long.Parse(words[1], CultureInfo.InvariantCulture));
                        var identity = _labIdentities[words[2]];
                        var steam = 76561198000009000UL + (ulong)(identity & 0xFFF);
                        lock (LabSteam)
                        {
                            LabSteam[steam] = identity;
                        }

                        var cell = new Vector3I(int.Parse(words[3], CultureInfo.InvariantCulture), int.Parse(words[4], CultureInfo.InvariantCulture), int.Parse(words[5], CultureInfo.InvariantCulture));
                        var definition = new MyDefinitionId(typeof(MyObjectBuilder_CubeBlock), "LargeBlockArmorBlock");
                        var location = new MyCubeGrid.MyBlockLocation(definition, cell, cell, cell, Quaternion.Identity, 0, identity);
                        var locations = new HashSet<MyCubeGrid.MyBlockLocation> { location };
                        var visuals = new MyCubeGrid.MyBlockVisuals(0, MyStringHash.NullOrEmpty, false, false);
                        var request = typeof(MyCubeGrid).GetMethod("BuildBlocksRequest", BindingFlags.Instance | BindingFlags.Public | BindingFlags.NonPublic);
                        var current = typeof(VRage.Network.MyEventContext).GetField("m_current", BindingFlags.Static | BindingFlags.NonPublic | BindingFlags.Public);
                        var set = typeof(VRage.Network.MyEventContext).GetMethod("Set", BindingFlags.Static | BindingFlags.NonPublic | BindingFlags.Public);
                        var refusedBefore = Interlocked.Read(ref PveBuildRefusals);
                        var allowedBefore = Interlocked.Read(ref PveBuildAllowed);
                        var blocksBefore = grid.BlocksCount;
                        var previous = current.GetValue(null);
                        var keenError = string.Empty;
                        try
                        {
                            set.Invoke(null, new object[] { new VRage.Network.EndpointId(steam), null, false });
                            request.Invoke(grid, new object[] { visuals, locations, 0L, true, identity });
                        }
                        catch (TargetInvocationException error)
                        {
                            // Keen's own handler, after the prefix let it through (a scripted sender has no client).
                            var inner = error.InnerException ?? error;
                            keenError = inner.GetType().Name + " " + CommandWorker.Truncate(inner.Message, 120);
                        }
                        finally
                        {
                            current.SetValue(null, previous);
                        }

                        result.Add("keenError");
                        result.Add(keenError);
                        result.Add("steam");
                        result.Add(steam.ToString(CultureInfo.InvariantCulture));
                        result.Add("refused");
                        result.Add((Interlocked.Read(ref PveBuildRefusals) - refusedBefore).ToString(CultureInfo.InvariantCulture));
                        result.Add("allowed");
                        result.Add((Interlocked.Read(ref PveBuildAllowed) - allowedBefore).ToString(CultureInfo.InvariantCulture));
                        result.Add("blocksBefore");
                        result.Add(blocksBefore.ToString(CultureInfo.InvariantCulture));
                        result.Add("blocksNow");
                        result.Add(grid.BlocksCount.ToString(CultureInfo.InvariantCulture));
                        result.Add("patch");
                        result.Add(_pveBuildPatch);
                        break;
                    }
                    case "weld-projection":
                    {
                        // weld-projection <projectorBlock> <labIdentity>: Keen's own MyProjectorBase.BuildInternal
                        // with no network sender and builtBy = that identity, as a ship welder calls it (L5-16).
                        var projector = (MyProjectorBase)MyEntities.GetEntityById(long.Parse(words[1], CultureInfo.InvariantCulture));
                        var identity = _labIdentities[words[2]];
                        var internalBuild = typeof(MyProjectorBase).GetMethod("BuildInternal", BindingFlags.Instance | BindingFlags.Public | BindingFlags.NonPublic);
                        var refusedBefore = Interlocked.Read(ref PveBuildRefusals);
                        var allowedBefore = Interlocked.Read(ref PveBuildAllowed);
                        var keenError = string.Empty;
                        try
                        {
                            internalBuild.Invoke(projector, new object[] { Vector3I.Zero, identity, projector.EntityId, true, identity });
                        }
                        catch (TargetInvocationException error)
                        {
                            var inner = error.InnerException ?? error;
                            keenError = inner.GetType().Name;
                        }

                        result.Add("refused");
                        result.Add((Interlocked.Read(ref PveBuildRefusals) - refusedBefore).ToString(CultureInfo.InvariantCulture));
                        result.Add("allowed");
                        result.Add((Interlocked.Read(ref PveBuildAllowed) - allowedBefore).ToString(CultureInfo.InvariantCulture));
                        result.Add("keenError");
                        result.Add(keenError);
                        break;
                    }
                    case "paste":
                    {
                        // paste <grid> <labIdentity>: Keen's own PasteBlocksToGridServer_Implementation raised as
                        // a client event (scripted Steam ID), with nothing to paste: only the decision is read.
                        var grid = (MyCubeGrid)MyEntities.GetEntityById(long.Parse(words[1], CultureInfo.InvariantCulture));
                        var identity = _labIdentities[words[2]];
                        var steam = 76561198000009000UL + (ulong)(identity & 0xFFF);
                        lock (LabSteam)
                        {
                            LabSteam[steam] = identity;
                        }

                        var paste = typeof(MyCubeGrid).GetMethod("PasteBlocksToGridServer_Implementation", BindingFlags.Instance | BindingFlags.Public | BindingFlags.NonPublic);
                        var current = typeof(VRage.Network.MyEventContext).GetField("m_current", BindingFlags.Static | BindingFlags.NonPublic | BindingFlags.Public);
                        var set = typeof(VRage.Network.MyEventContext).GetMethod("Set", BindingFlags.Static | BindingFlags.NonPublic | BindingFlags.Public);
                        var refusedBefore = Interlocked.Read(ref PveBuildRefusals);
                        var allowedBefore = Interlocked.Read(ref PveBuildAllowed);
                        var previous = current.GetValue(null);
                        var keenError = string.Empty;
                        try
                        {
                            set.Invoke(null, new object[] { new VRage.Network.EndpointId(steam), null, false });
                            paste.Invoke(grid, new object[] { new List<MyObjectBuilder_CubeGrid>(), 0L, false, new List<ulong>() });
                        }
                        catch (TargetInvocationException error)
                        {
                            var inner = error.InnerException ?? error;
                            keenError = inner.GetType().Name;
                        }
                        finally
                        {
                            current.SetValue(null, previous);
                        }

                        result.Add("refused");
                        result.Add((Interlocked.Read(ref PveBuildRefusals) - refusedBefore).ToString(CultureInfo.InvariantCulture));
                        result.Add("allowed");
                        result.Add((Interlocked.Read(ref PveBuildAllowed) - allowedBefore).ToString(CultureInfo.InvariantCulture));
                        result.Add("keenError");
                        result.Add(keenError);
                        break;
                    }
                    case "merge-static":
                    {
                        // merge-static <targetGrid> <labIdentity> <x> <y> <z>: a new static grid of one
                        // armor block built by that identity at the target's cell (x,y,z), then Keen's own
                        // DetectMerge, as MyCubeBuilder.AfterGridBuild runs it for a placed static block.
                        var target = (MyCubeGrid)MyEntities.GetEntityById(long.Parse(words[1], CultureInfo.InvariantCulture));
                        var identity = _labIdentities[words[2]];
                        var cell = new Vector3I(int.Parse(words[3], CultureInfo.InvariantCulture), int.Parse(words[4], CultureInfo.InvariantCulture), int.Parse(words[5], CultureInfo.InvariantCulture));
                        var matrix = target.WorldMatrix;
                        var builder = new MyObjectBuilder_CubeGrid
                        {
                            GridSizeEnum = target.GridSizeEnum,
                            IsStatic = true,
                            PersistentFlags = MyPersistentEntityFlags2.InScene | MyPersistentEntityFlags2.Enabled,
                            PositionAndOrientation = new MyPositionAndOrientation(target.GridIntegerToWorld(cell), matrix.Forward, matrix.Up),
                            DisplayName = "lab-placed",
                            CubeBlocks = new List<MyObjectBuilder_CubeBlock> { new MyObjectBuilder_CubeBlock { SubtypeName = "LargeBlockArmorBlock", Min = new SerializableVector3I(0, 0, 0), BuiltBy = identity } }
                        };
                        MyAPIGateway.Entities.RemapObjectBuilder(builder);
                        var placed = (MyCubeGrid)MyAPIGateway.Entities.CreateFromObjectBuilderAndAdd(builder);
                        var refusedBefore = Interlocked.Read(ref PveMergeRefusals);
                        var targetBefore = target.BlocksCount;
                        MySlimBlock first = null;
                        foreach (var slim in placed.CubeBlocks)
                        {
                            first = slim;
                        }

                        var merged = placed.DetectMerge(first, null, null, true);
                        result.Add("placed");
                        result.Add(placed.EntityId.ToString(CultureInfo.InvariantCulture));
                        result.Add("merged");
                        result.Add(merged != null ? "true" : "false");
                        result.Add("refused");
                        result.Add((Interlocked.Read(ref PveMergeRefusals) - refusedBefore).ToString(CultureInfo.InvariantCulture));
                        result.Add("targetBlocks");
                        result.Add(targetBefore.ToString(CultureInfo.InvariantCulture) + "->" + target.BlocksCount.ToString(CultureInfo.InvariantCulture));
                        result.Add("placedOpen");
                        result.Add(!placed.Closed && !placed.MarkedForClose ? "true" : "false");
                        result.Add("patch");
                        result.Add(_pveBuildPatch);
                        break;
                    }
                    case "merge-block":
                    {
                        // merge-block <gridA> <gridB> <x> <y> <z>: Keen's own MergeGrid_MergeBlock (what a
                        // merge block calls once locked), gridB placed at offset (x,y,z) in gridA.
                        var a = (MyCubeGrid)MyEntities.GetEntityById(long.Parse(words[1], CultureInfo.InvariantCulture));
                        var b = (MyCubeGrid)MyEntities.GetEntityById(long.Parse(words[2], CultureInfo.InvariantCulture));
                        var offset = new Vector3I(int.Parse(words[3], CultureInfo.InvariantCulture), int.Parse(words[4], CultureInfo.InvariantCulture), int.Parse(words[5], CultureInfo.InvariantCulture));
                        var refusedBefore = Interlocked.Read(ref PveMergeRefusals);
                        var before = a.BlocksCount;
                        var otherBefore = b.BlocksCount;
                        MyCubeGrid merged = null;
                        var keenError = string.Empty;
                        try
                        {
                            merged = a.MergeGrid_MergeBlock(b, offset, true);
                        }
                        catch (Exception error)
                        {
                            keenError = error.GetType().Name + " " + CommandWorker.Truncate(error.Message, 120);
                        }

                        result.Add("keenError");
                        result.Add(keenError);
                        result.Add("otherBlocks");
                        result.Add(otherBefore.ToString(CultureInfo.InvariantCulture) + "->" + (b.Closed ? "closed" : b.BlocksCount.ToString(CultureInfo.InvariantCulture)));
                        result.Add("merged");
                        result.Add(merged != null ? "true" : "false");
                        result.Add("refused");
                        result.Add((Interlocked.Read(ref PveMergeRefusals) - refusedBefore).ToString(CultureInfo.InvariantCulture));
                        result.Add("blocks");
                        result.Add(before.ToString(CultureInfo.InvariantCulture) + "->" + a.BlocksCount.ToString(CultureInfo.InvariantCulture));
                        result.Add("otherOpen");
                        result.Add(!b.Closed && !b.MarkedForClose ? "true" : "false");
                        break;
                    }
                    case "give":
                    {
                        // give <grid> <labIdentity>: vanilla's ownership change only (the builder stays).
                        var grid = (MyCubeGrid)MyEntities.GetEntityById(long.Parse(words[1], CultureInfo.InvariantCulture));
                        grid.ChangeGridOwnership(_labIdentities[words[2]], MyOwnershipShareModeEnum.None);
                        result.Add("owner");
                        result.Add(GridOwner(grid).ToString(CultureInfo.InvariantCulture));
                        result.Add("builders");
                        result.Add(Builders(grid));
                        break;
                    }
                    case "builder":
                    {
                        // builder <grid> <fromLabIdentity> <toLabIdentity>: Keen's own builder transfer (what an
                        // accepted vanilla grid transfer runs), called directly (lab only).
                        var grid = (MyCubeGrid)MyEntities.GetEntityById(long.Parse(words[1], CultureInfo.InvariantCulture));
                        var from = _labIdentities[words[2]];
                        var to = _labIdentities[words[3]];
                        var method = typeof(MyCubeGrid).GetMethod("TransferBlocksBuiltByID", BindingFlags.Instance | BindingFlags.Static | BindingFlags.Public | BindingFlags.NonPublic,
                            null, new[] { typeof(long), typeof(long) }, null);
                        result.Add("via");
                        if (method != null && !method.IsStatic)
                        {
                            method.Invoke(grid, new object[] { from, to });
                            result.Add("TransferBlocksBuiltByID");
                        }
                        else
                        {
                            result.Add(method == null ? "no-method" : "static-method");
                        }

                        result.Add("builders");
                        result.Add(Builders(grid));
                        break;
                    }
                    case "own":
                    {
                        // own <block> <labIdentity|nobody>: change one block's owner (its builder stays).
                        var block = (MyCubeBlock)MyEntities.GetEntityById(long.Parse(words[1], CultureInfo.InvariantCulture));
                        block.ChangeOwner(words[2] == "nobody" ? 0 : _labIdentities[words[2]], MyOwnershipShareModeEnum.None);
                        result.Add("owner");
                        result.Add(block.OwnerId.ToString(CultureInfo.InvariantCulture));
                        result.Add("builtBy");
                        result.Add(block.BuiltBy.ToString(CultureInfo.InvariantCulture));
                        break;
                    }
                    case "weigh":
                    {
                        // weigh <targetEntity> <attackerEntity>: who the handler sees on each side.
                        Vector3D position;
                        var victims = TargetOwners(Destroyable(long.Parse(words[1], CultureInfo.InvariantCulture)), out position);
                        var attackers = AttackerOwners(long.Parse(words[2], CultureInfo.InvariantCulture), victims);
                        result.Add("victims");
                        result.Add(Join(victims));
                        result.Add("attackers");
                        result.Add(Join(attackers));
                        break;
                    }
                    case "status":
                        result.Add("status");
                        result.Add(PveStatus(Number(words[1]), Number(words[2]), Number(words[3])));
                        break;
                    case "stats":
                        result.AddRange(PveCounters.Snapshot(words.Length > 1 && words[1] == "reset"));
                        result.Add("cache");
                        result.Add(_pveCache != null ? _pveCache.Count.ToString(CultureInfo.InvariantCulture) : "0");
                        result.Add("config");
                        result.Add(_pve.Describe());
                        result.Add("turretPatch");
                        result.Add(_pvePatch);
                        break;
                    case "remove":
                    {
                        var entity = MyEntities.GetEntityById(long.Parse(words[1], CultureInfo.InvariantCulture));
                        if (entity != null)
                        {
                            entity.Close();
                        }

                        result.Add("removed");
                        result.Add(entity != null ? "true" : "false");
                        break;
                    }
                    default:
                        result.Add("error");
                        result.Add("unknown-verb");
                        break;
                }
            }
            catch (Exception error)
            {
                result.Add("error");
                result.Add(error.GetType().Name + " " + CommandWorker.Truncate(error.Message, 200) + " " +
                           CommandWorker.Truncate((error.StackTrace ?? string.Empty).Replace("\r", " ").Replace("\n", " "), 300));
            }

            _worker.Report("lab-pve", result.ToArray());
        }

        private static string Join(IEnumerable<long> ids)
        {
            var parts = new List<string>();
            foreach (var id in ids)
            {
                parts.Add(id.ToString(CultureInfo.InvariantCulture));
            }

            return string.Join(",", parts.ToArray());
        }

        /// <summary>Lab: each builder on a grid with its block count, plus the big and small owners.</summary>
        private static string Builders(MyCubeGrid grid)
        {
            var counts = new SortedDictionary<long, int>();
            foreach (var slim in grid.CubeBlocks)
            {
                int count;
                counts.TryGetValue(slim.BuiltBy, out count);
                counts[slim.BuiltBy] = count + 1;
            }

            var parts = new List<string>();
            foreach (var pair in counts)
            {
                parts.Add(pair.Key.ToString(CultureInfo.InvariantCulture) + ":" + pair.Value.ToString(CultureInfo.InvariantCulture));
            }

            return string.Join(",", parts.ToArray()) + " big=" + Join(grid.BigOwners) + " small=" + Join(grid.SmallOwners);
        }

        private static double Number(string text)
        {
            return double.Parse(text, NumberStyles.Float, CultureInfo.InvariantCulture);
        }

        private static IMyDestroyableObject Destroyable(long entityId)
        {
            var entity = MyEntities.GetEntityById(entityId);
            var grid = entity as MyCubeGrid;
            if (grid != null)
            {
                // A grid: its first armour block (the target a gun hits).
                foreach (var block in grid.GetBlocks())
                {
                    if (block.FatBlock == null)
                    {
                        return block;
                    }
                }
            }

            var fat = entity as MyCubeBlock;
            if (fat != null)
            {
                return fat.SlimBlock;
            }

            return (IMyDestroyableObject)entity;
        }

        /// <summary>
        /// A three-block armour row (built by <paramref name="armorBy"/>) plus one owned functional
        /// block, so the grid has a big owner; and <paramref name="extraCount"/> small containers
        /// owned and built by <paramref name="extraOwner"/> (L5-15: outnumbering the owner).
        /// </summary>
        private static MyCubeGrid SpawnLabGrid(string name, long owner, double x, double y, double z, string kind, bool isStatic, long armorBy, long extraOwner, int extraCount)
        {
            var builder = new MyObjectBuilder_CubeGrid
            {
                GridSizeEnum = MyCubeSize.Large,
                IsStatic = isStatic,
                PersistentFlags = MyPersistentEntityFlags2.InScene | MyPersistentEntityFlags2.Enabled,
                PositionAndOrientation = new MyPositionAndOrientation(new Vector3D(x, y, z), Vector3.Forward, Vector3.Up),
                DisplayName = name,
                CubeBlocks = new List<MyObjectBuilder_CubeBlock>()
            };
            for (var i = 0; i < 3; i++)
            {
                builder.CubeBlocks.Add(new MyObjectBuilder_CubeBlock { SubtypeName = "LargeBlockArmorBlock", Min = new SerializableVector3I(i, 0, 0), BuiltBy = armorBy });
            }

            MyObjectBuilder_CubeBlock extra;
            switch (kind)
            {
                case "turret":
                    extra = new MyObjectBuilder_InteriorTurret { SubtypeName = "LargeInteriorTurret" };
                    break;
                case "grinder":
                    extra = new MyObjectBuilder_ShipGrinder { SubtypeName = "LargeShipGrinder" };
                    break;
                case "warhead":
                    extra = new MyObjectBuilder_Warhead { SubtypeName = "LargeWarhead" };
                    break;
                case "projector":
                    extra = new MyObjectBuilder_Projector { SubtypeName = "LargeProjector" };
                    break;
                default:
                    extra = new MyObjectBuilder_CargoContainer { SubtypeName = "LargeBlockSmallContainer" };
                    break;
            }

            extra.Min = new SerializableVector3I(1, 1, 0);
            extra.Owner = owner;
            extra.BuiltBy = owner;
            extra.ShareMode = MyOwnershipShareModeEnum.None;
            builder.CubeBlocks.Add(extra);
            for (var i = 0; i < extraCount; i++)
            {
                // Large small-containers are 1x1x1: a row above the armour.
                builder.CubeBlocks.Add(new MyObjectBuilder_CargoContainer
                {
                    SubtypeName = "LargeBlockSmallContainer",
                    Min = new SerializableVector3I(i, 2, 0),
                    Owner = extraOwner,
                    BuiltBy = extraOwner,
                    ShareMode = MyOwnershipShareModeEnum.None
                });
            }

            MyAPIGateway.Entities.RemapObjectBuilder(builder);
            var grid = (MyCubeGrid)MyAPIGateway.Entities.CreateFromObjectBuilderAndAdd(builder);
            if (owner != 0 && extraCount == 0)
            {
                grid.ChangeGridOwnership(owner, MyOwnershipShareModeEnum.None);
            }

            return grid;
        }
    }
}
