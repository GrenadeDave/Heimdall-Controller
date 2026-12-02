using System;
using System.Collections.Generic;
using System.Globalization;
using System.IO;
using System.Text;
using System.Web.Script.Serialization;
using Heimdall.Native.Destination;
using Sandbox.Game.World;
using Sandbox.ModAPI;
using VRage.Game;
using VRage.Game.ModAPI;
using VRage.Plugins;

namespace Heimdall.Native.Registry
{
    /// <summary>
    /// L1 slice F1, the plugin half of the cluster registry: it mirrors the
    /// Controller's faction registry into this world, and pushes the cluster
    /// identity of every Steam player it knows.
    ///
    /// The Controller is authoritative. Once a second, on the game thread:
    /// - Not yet in sync with the newest snapshot: apply it through ModAPI
    ///   faction calls (idempotent; repeated every 3 s until the world matches).
    ///   A Steam ID with no identity here gets one, bound to that Steam ID.
    /// - In sync: a stable difference from the synced state is a local change
    ///   (a player made it in the game). It goes to the Controller as one
    ///   batch with the revision last seen. Afterwards the worker re-reads the
    ///   snapshot: an accepted change matches at once; a refused one (another
    ///   node changed the faction first) is put back to the registry's state.
    ///   So two nodes never keep different versions of a faction.
    ///
    /// Only player factions whose founder has a Steam ID are mirrored; NPC
    /// factions stay per world. All Controller traffic is on the worker thread.
    ///
    /// Environment: HEIMDALL_BRIDGE_FILE (credential), HEIMDALL_REGISTRY_REPORT
    /// (ndjson events), HEIMDALL_REGISTRY_AFTER (seconds after session ready,
    /// default 10), HEIMDALL_REGISTRY_WAIT (long-poll seconds, default 3),
    /// HEIMDALL_REGISTRY_LAB_INBOX (lab only: action files a harness writes, to
    /// make faction changes the way a player's client would request them).
    /// </summary>
    public sealed class RegistryPlugin : IPlugin
    {
        private const int FramesPerSecond = 60;
        private const int ApplyEverySeconds = 3;
        private const int StuckAfterSeconds = 90;
        private const int IdentityEverySeconds = 10;

        private readonly object _reportGate = new object();
        private readonly JavaScriptSerializer _json = new JavaScriptSerializer();
        private readonly JavaScriptSerializer _reportJson = new JavaScriptSerializer();
        private string _report;
        private string _inbox;
        private BridgeCredential _credential;
        private RegistryWorker _worker;
        private long _frame;
        private long _startFrame;
        private long _readyFrame = -1;

        private long _syncedVersion = -1;
        private ClusterState _baseline;
        private ClusterState _basis;
        private int _attempts;
        private string _pending;
        private string _lastLocal;
        private long _batch;
        private long _awaitBatch;
        private long _ticks;

        public void Init(object gameInstance)
        {
            _report = Environment.GetEnvironmentVariable("HEIMDALL_REGISTRY_REPORT");
            _inbox = Environment.GetEnvironmentVariable("HEIMDALL_REGISTRY_LAB_INBOX");
            int after;
            _startFrame = (int.TryParse(Environment.GetEnvironmentVariable("HEIMDALL_REGISTRY_AFTER"), out after) && after >= 0 ? after : 10)
                * (long)FramesPerSecond;
            string reason;
            var bridge = Environment.GetEnvironmentVariable("HEIMDALL_BRIDGE_FILE");
            _credential = string.IsNullOrEmpty(bridge) ? null : BridgeCredential.Load(bridge, out reason);
            if (_credential == null)
            {
                reason = string.IsNullOrEmpty(bridge) ? "no-bridge-file" : "bridge-unavailable";
            }
            else
            {
                reason = string.Empty;
            }

            Write("registry-init", "node", _credential == null ? string.Empty : _credential.Node, "bridge", _credential == null ? reason : "loaded",
                "labInbox", string.IsNullOrEmpty(_inbox) ? "off" : "on");
        }

        public void Update()
        {
            _frame++;
            try
            {
                if (_readyFrame < 0)
                {
                    if (MySession.Static == null || !MySession.Static.Ready || MyAPIGateway.Session == null || MyAPIGateway.Session.Factions == null)
                    {
                        return;
                    }

                    _readyFrame = _frame;
                    Write("session-ready", "frame", _frame);
                }

                if (_frame - _readyFrame < _startFrame || _frame % FramesPerSecond != 0)
                {
                    return;
                }

                if (_worker == null && _credential != null)
                {
                    _worker = new RegistryWorker(_credential, WaitSeconds(), Write);
                    _worker.Start();
                    Write("worker-started");
                }

                _ticks++;
                LabAction();
                if (_worker == null)
                {
                    return;
                }

                if (_ticks % IdentityEverySeconds == 1)
                {
                    OfferIdentities();
                }

                Sync();
            }
            catch (Exception error)
            {
                Write("tick-error", "error", error.GetType().Name + ": " + error.Message);
            }
        }

        public void Dispose()
        {
            if (_worker != null)
            {
                _worker.Stop();
                _worker = null;
            }
        }

        private static int WaitSeconds()
        {
            int wait;
            return int.TryParse(Environment.GetEnvironmentVariable("HEIMDALL_REGISTRY_WAIT"), out wait) && wait >= 0 ? wait : 3;
        }

        // ------------------------------------------------------------ sync

        private void Sync()
        {
            long version;
            var registry = _worker.Latest(out version);
            if (registry == null)
            {
                return;
            }

            Dictionary<string, long> ids;
            var local = ReadLocal(out ids);
            var described = local.Describe();
            if (described != _lastLocal)
            {
                _lastLocal = described;
                Write("local-state", "state", described);
            }

            if (_awaitBatch > 0)
            {
                if (_worker.FinishedBatch < _awaitBatch)
                {
                    return;
                }

                _awaitBatch = 0;
            }

            if (version != _syncedVersion)
            {
                if (local.SameContent(registry))
                {
                    _syncedVersion = version;
                    _baseline = local;
                    _basis = registry;
                    _attempts = 0;
                    _pending = null;
                    Write("synced", "sequence", registry.Sequence, "state", described);
                    return;
                }

                if (_attempts % ApplyEverySeconds == 0)
                {
                    Apply(registry, local, ids);
                }

                _attempts++;
                if (_attempts == StuckAfterSeconds)
                {
                    Write("apply-stuck", "sequence", registry.Sequence, "registry", registry.Describe(), "local", described);
                }

                return;
            }

            if (local.SameContent(_baseline))
            {
                _pending = null;
                return;
            }

            // A local change: wait one more second for it to settle (a join is
            // a request then an accept), then send it.
            if (described != _pending)
            {
                _pending = described;
                return;
            }

            string unsupported;
            var ops = FactionDiff.LocalChanges(_baseline, local, out unsupported);
            _pending = null;
            _syncedVersion = -1;
            if (unsupported != null || ops.Count == 0)
            {
                // Not expressible in the registry: the registry's state comes back.
                Write("local-change-refused", "reason", unsupported ?? "no-ops", "state", described);
                return;
            }

            _batch++;
            _awaitBatch = _batch;
            _worker.Submit(new OpBatch { Id = _batch, Ops = ops, Basis = _basis });
            Write("local-change", "batch", _batch, "ops", string.Join(",", ops.ConvertAll(op => op.ToString()).ToArray()));
        }

        /// <summary>The mirrored part of this world, plus local faction IDs by tag.</summary>
        private static ClusterState ReadLocal(out Dictionary<string, long> ids)
        {
            ids = new Dictionary<string, long>(StringComparer.Ordinal);
            var state = new ClusterState();
            var factions = MyAPIGateway.Session.Factions;
            foreach (var faction in factions.Factions.Values)
            {
                if (faction == null || faction.IsEveryoneNpc())
                {
                    continue;
                }

                var founder = Steam(faction.FounderId);
                if (founder == 0)
                {
                    continue;
                }

                var mirrored = new FactionState
                {
                    Tag = faction.Tag ?? string.Empty,
                    Name = faction.Name ?? string.Empty,
                    Description = faction.Description ?? string.Empty,
                    PrivateInfo = faction.PrivateInfo ?? string.Empty,
                    OpenJoin = faction.AutoAcceptMember,
                };
                foreach (var member in faction.Members)
                {
                    var steam = Steam(member.Key);
                    if (steam != 0)
                    {
                        mirrored.Members[Text(steam)] = member.Value.IsFounder ? "founder" : member.Value.IsLeader ? "leader" : "member";
                    }
                }

                foreach (var request in faction.JoinRequests)
                {
                    var steam = Steam(request.Key);
                    if (steam != 0 && !mirrored.Members.ContainsKey(Text(steam)))
                    {
                        mirrored.Members[Text(steam)] = "applicant";
                    }
                }

                state.ByTag[mirrored.Tag] = mirrored;
                ids[mirrored.Tag] = faction.FactionId;
            }

            var tags = new List<string>(ids.Keys);
            for (var i = 0; i < tags.Count; i++)
            {
                for (var j = i + 1; j < tags.Count; j++)
                {
                    var relation = factions.GetRelationBetweenFactions(ids[tags[i]], ids[tags[j]]);
                    var text = relation == MyRelationsBetweenFactions.Enemies ? "war"
                        : relation == MyRelationsBetweenFactions.Friends ? "friends"
                        : "peace";
                    if (text != "peace")
                    {
                        state.Relations[ClusterState.PairKey(tags[i], tags[j])] = text;
                    }
                }
            }

            return state;
        }

        /// <summary>One idempotent pass towards the registry's state. Calls that need a second pass wait for the next.</summary>
        private void Apply(ClusterState registry, ClusterState local, Dictionary<string, long> ids)
        {
            var factions = MyAPIGateway.Session.Factions;
            var actions = new List<string>();

            // Pass 1: removals, so a player who moved leaves before joining.
            foreach (var mine in local.ByTag.Values)
            {
                FactionState wanted;
                var id = ids[mine.Tag];
                if (!registry.ByTag.TryGetValue(mine.Tag, out wanted) || wanted.Founder != mine.Founder)
                {
                    Try(actions, "remove:" + mine.Tag, () => factions.RemoveFaction(id));
                    continue;
                }

                foreach (var member in mine.Members)
                {
                    string rank;
                    if (member.Value == "founder" || (wanted.Members.TryGetValue(member.Key, out rank) && (rank == "applicant") == (member.Value == "applicant")))
                    {
                        continue;
                    }

                    var player = Identity(member.Key);
                    if (member.Value == "applicant")
                    {
                        Try(actions, "cancel-join:" + mine.Tag + "/" + member.Key, () => factions.CancelJoinRequest(id, player));
                    }
                    else
                    {
                        Try(actions, "kick:" + mine.Tag + "/" + member.Key, () => factions.KickMember(id, player));
                    }
                }
            }

            if (actions.Count > 0)
            {
                Write("apply", "sequence", registry.Sequence, "attempt", _attempts, "actions", string.Join(",", actions.ToArray()));
                return;
            }

            // Pass 2: factions, fields, members and ranks.
            foreach (var wanted in registry.ByTag.Values)
            {
                var founderSteam = wanted.Founder;
                if (founderSteam == null)
                {
                    continue;
                }

                var founder = EnsureIdentity(founderSteam, actions);
                if (founder == 0)
                {
                    continue;
                }

                var faction = factions.TryGetFactionByTag(wanted.Tag);
                if (faction == null)
                {
                    Try(actions, "create:" + wanted.Tag, () => factions.CreateFaction(founder, wanted.Tag, wanted.Name, wanted.Description, wanted.PrivateInfo));
                    continue;
                }

                if (faction.IsEveryoneNpc())
                {
                    actions.Add("tag-is-npc:" + wanted.Tag);
                    continue;
                }

                var id = faction.FactionId;
                if (faction.Name != wanted.Name || (faction.Description ?? string.Empty) != wanted.Description
                    || (faction.PrivateInfo ?? string.Empty) != wanted.PrivateInfo)
                {
                    Try(actions, "edit:" + wanted.Tag, () => factions.EditFaction(id, wanted.Tag, wanted.Name, wanted.Description, wanted.PrivateInfo));
                }

                if (faction.AutoAcceptMember != wanted.OpenJoin)
                {
                    var peace = faction.AutoAcceptPeace;
                    Try(actions, "auto-accept:" + wanted.Tag, () => factions.ChangeAutoAccept(id, founder, wanted.OpenJoin, peace));
                }

                foreach (var member in wanted.Members)
                {
                    if (member.Value == "founder")
                    {
                        continue;
                    }

                    var player = EnsureIdentity(member.Key, actions);
                    if (player == 0)
                    {
                        continue;
                    }

                    var key = wanted.Tag + "/" + member.Key;
                    if (member.Value == "applicant")
                    {
                        if (!faction.IsMember(player) && !faction.JoinRequests.ContainsKey(player))
                        {
                            Try(actions, "request:" + key, () => factions.SendJoinRequest(id, player));
                        }

                        continue;
                    }

                    if (!faction.IsMember(player))
                    {
                        Try(actions, "join:" + key, () =>
                        {
                            factions.SendJoinRequest(id, player);
                            factions.AcceptJoin(id, player);
                        });
                        continue;
                    }

                    var leader = faction.IsLeader(player) && !faction.IsFounder(player);
                    if (member.Value == "leader" && !leader)
                    {
                        Try(actions, "promote:" + key, () => factions.PromoteMember(id, player));
                    }
                    else if (member.Value == "member" && leader)
                    {
                        Try(actions, "demote:" + key, () => factions.DemoteMember(id, player));
                    }
                }
            }

            // Pass 3: relations between mirrored factions present here.
            foreach (var a in registry.ByTag.Keys)
            {
                foreach (var b in registry.ByTag.Keys)
                {
                    if (string.CompareOrdinal(a, b) >= 0)
                    {
                        continue;
                    }

                    var fa = factions.TryGetFactionByTag(a);
                    var fb = factions.TryGetFactionByTag(b);
                    if (fa == null || fb == null)
                    {
                        continue;
                    }

                    var want = registry.Relation(a, b);
                    var have = local.ByTag.ContainsKey(a) && local.ByTag.ContainsKey(b) ? local.Relation(a, b) : "unknown";
                    if (want == have)
                    {
                        continue;
                    }

                    var ia = fa.FactionId;
                    var ib = fb.FactionId;
                    var key = a + "|" + b + "=" + want;
                    if (want == "war")
                    {
                        Try(actions, "war:" + key, () => factions.DeclareWar(ia, ib));
                    }
                    else if (want == "friends")
                    {
                        Try(actions, "friends:" + key, () =>
                        {
                            factions.SetReputation(ia, ib, 1500);
                            factions.SetReputation(ib, ia, 1500);
                        });
                    }
                    else if (have == "war")
                    {
                        Try(actions, "peace:" + key, () =>
                        {
                            factions.SendPeaceRequest(ia, ib);
                            factions.AcceptPeace(ib, ia);
                        });
                    }
                    else
                    {
                        Try(actions, "neutral:" + key, () =>
                        {
                            factions.SetReputation(ia, ib, 0);
                            factions.SetReputation(ib, ia, 0);
                        });
                    }
                }
            }

            Write("apply", "sequence", registry.Sequence, "attempt", _attempts, "actions", string.Join(",", actions.ToArray()));
        }

        private void Try(List<string> actions, string name, Action action)
        {
            try
            {
                action();
                actions.Add(name);
            }
            catch (Exception error)
            {
                actions.Add(name + "!" + error.GetType().Name);
            }
        }

        /// <summary>The local identity of a Steam ID, created and bound if this world has none (F1 identity binding).</summary>
        private long EnsureIdentity(string steam, List<string> actions)
        {
            var existing = Identity(steam);
            if (existing != 0)
            {
                return existing;
            }

            ulong parsed;
            if (!ulong.TryParse(steam, NumberStyles.None, CultureInfo.InvariantCulture, out parsed) || parsed == 0)
            {
                return 0;
            }

            var name = _worker.DisplayName(steam) ?? "Player " + steam;
            string detail;
            var identity = LabIdentity.Bind(parsed, name, out detail);
            actions.Add("identity:" + steam + "=" + detail);
            Write("identity-bound", "steam", steam, "identity", identity, "name", name, "detail", detail);
            return detail == "bound" || detail == "existing" ? identity : 0;
        }

        private static long Identity(string steam)
        {
            ulong parsed;
            return ulong.TryParse(steam, NumberStyles.None, CultureInfo.InvariantCulture, out parsed)
                ? MyAPIGateway.Players.TryGetIdentityId(parsed)
                : 0;
        }

        private static ulong Steam(long identity)
        {
            return identity == 0 ? 0 : MyAPIGateway.Players.TryGetSteamId(identity);
        }

        private static string Text(ulong value)
        {
            return value.ToString(CultureInfo.InvariantCulture);
        }

        // ------------------------------------------------------------ identities

        /// <summary>Offer the cluster identity record of every Steam player this world knows.</summary>
        private void OfferIdentities()
        {
            var identities = new List<IMyIdentity>();
            MyAPIGateway.Players.GetAllIdentites(identities, null);
            var npcFactions = new List<IMyFaction>();
            foreach (var faction in MyAPIGateway.Session.Factions.Factions.Values)
            {
                if (faction != null && faction.IsEveryoneNpc() && ValidTag(faction.Tag) && npcFactions.Count < 128)
                {
                    npcFactions.Add(faction);
                }
            }

            foreach (var identity in identities)
            {
                var steam = Steam(identity.IdentityId);
                var name = (identity.DisplayName ?? string.Empty).Trim();
                if (steam == 0 || name.Length == 0)
                {
                    continue;
                }

                var record = new Dictionary<string, object>
                {
                    { "displayName", name.Length > 64 ? name.Substring(0, 64) : name },
                    { "model", (identity.Model ?? string.Empty).Length > 128 ? string.Empty : identity.Model ?? string.Empty },
                };
                var color = identity.ColorMask;
                if (color.HasValue && Math.Abs(color.Value.X) <= 1 && Math.Abs(color.Value.Y) <= 1 && Math.Abs(color.Value.Z) <= 1)
                {
                    record["colorMaskHsv"] = new[] { color.Value.X, color.Value.Y, color.Value.Z };
                }

                var reputation = new SortedDictionary<string, object>(StringComparer.Ordinal);
                foreach (var faction in npcFactions)
                {
                    var value = MyAPIGateway.Session.Factions.GetReputationBetweenPlayerAndFaction(identity.IdentityId, faction.FactionId);
                    reputation[faction.Tag] = Math.Max(-1500, Math.Min(1500, value));
                }

                record["reputation"] = reputation;
                _worker.OfferIdentity(Text(steam), _json.Serialize(record));
            }
        }

        private static bool ValidTag(string tag)
        {
            if (string.IsNullOrEmpty(tag) || tag.Length > 8)
            {
                return false;
            }

            foreach (var character in tag)
            {
                if (char.IsControl(character) || char.IsWhiteSpace(character))
                {
                    return false;
                }
            }

            return true;
        }

        // ------------------------------------------------------------ lab

        /// <summary>
        /// Lab only: one action file per second from the inbox, run through the
        /// same ModAPI calls a player's request ends in (a client would make
        /// them through the faction screen). The file is deleted after.
        /// </summary>
        private void LabAction()
        {
            if (string.IsNullOrEmpty(_inbox) || !Directory.Exists(_inbox))
            {
                return;
            }

            var files = Directory.GetFiles(_inbox, "*.json");
            if (files.Length == 0)
            {
                return;
            }

            Array.Sort(files, StringComparer.Ordinal);
            var file = files[0];
            string outcome;
            Dictionary<string, object> action = null;
            try
            {
                action = _json.Deserialize<Dictionary<string, object>>(File.ReadAllText(file, Encoding.UTF8));
                outcome = RunLab(action);
            }
            catch (Exception error)
            {
                outcome = "error:" + error.GetType().Name + ":" + error.Message;
            }

            File.Delete(file);
            Write("lab-action", "file", Path.GetFileName(file), "action", action == null ? string.Empty : Field(action, "action"), "result", outcome);
        }

        private string RunLab(Dictionary<string, object> action)
        {
            var factions = MyAPIGateway.Session.Factions;
            var kind = Field(action, "action");
            var steam = Field(action, "steam");
            var tag = Field(action, "tag");
            if (kind == "bind")
            {
                string detail;
                var identity = LabIdentity.Bind(ulong.Parse(steam, CultureInfo.InvariantCulture), Field(action, "name"), out detail);
                return detail + ":" + identity.ToString(CultureInfo.InvariantCulture);
            }

            var player = Identity(steam);
            if (kind == "create")
            {
                if (player == 0)
                {
                    return "no-identity";
                }

                factions.CreateFaction(player, tag, Field(action, "name"), Field(action, "description"), string.Empty);
                return "ok";
            }

            var faction = factions.TryGetFactionByTag(tag);
            if (faction == null)
            {
                return "no-faction";
            }

            var id = faction.FactionId;
            switch (kind)
            {
                case "join":
                    factions.SendJoinRequest(id, player);
                    factions.AcceptJoin(id, player);
                    return "ok";
                case "request":
                    factions.SendJoinRequest(id, player);
                    return "ok";
                case "promote":
                    factions.PromoteMember(id, player);
                    return "ok";
                case "demote":
                    factions.DemoteMember(id, player);
                    return "ok";
                case "kick":
                    factions.KickMember(id, player);
                    return "ok";
                case "leave":
                    factions.MemberLeaves(id, player);
                    return "ok";
                case "edit":
                    factions.EditFaction(id, tag, Field(action, "name"), Field(action, "description"), faction.PrivateInfo ?? string.Empty);
                    return "ok";
                case "war":
                case "peace":
                    var other = factions.TryGetFactionByTag(Field(action, "other"));
                    if (other == null)
                    {
                        return "no-other";
                    }

                    if (kind == "war")
                    {
                        factions.DeclareWar(id, other.FactionId);
                    }
                    else
                    {
                        factions.SendPeaceRequest(id, other.FactionId);
                        factions.AcceptPeace(other.FactionId, id);
                    }

                    return "ok";
                default:
                    return "unknown-action";
            }
        }

        private static string Field(Dictionary<string, object> row, string key)
        {
            object value;
            return row != null && row.TryGetValue(key, out value) && value != null ? Convert.ToString(value, CultureInfo.InvariantCulture) : string.Empty;
        }

        // ------------------------------------------------------------ report

        private void Write(string name, params object[] fields)
        {
            if (string.IsNullOrEmpty(_report))
            {
                return;
            }

            var line = new Dictionary<string, object> { { "at", DateTime.UtcNow.ToString("o", CultureInfo.InvariantCulture) }, { "event", name } };
            for (var index = 0; index + 1 < fields.Length; index += 2)
            {
                line[Convert.ToString(fields[index], CultureInfo.InvariantCulture)] = Convert.ToString(fields[index + 1], CultureInfo.InvariantCulture);
            }

            // Called from the game thread and the worker: serialize under the lock,
            // with a serializer only the report uses.
            lock (_reportGate)
            {
                File.AppendAllText(_report, _reportJson.Serialize(line) + "\n", new UTF8Encoding(false));
            }
        }
    }
}
