using System;
using VRage.GameServices;
using System.Collections.Generic;
using System.Globalization;
using System.Reflection;
using Sandbox;
using Sandbox.Definitions;
using Sandbox.Engine.Multiplayer;
using Sandbox.Game;
using Sandbox.Game.Entities;
using Sandbox.Game.Entities.Character;
using Sandbox.Game.Gui;
using Sandbox.Game.World;
using Sandbox.ModAPI;
using VRage;
using VRage.Game;
using VRage.Game.Entity;
using VRage.Game.ModAPI;
using VRage.Network;
using VRage.ObjectBuilders;

namespace Heimdall.Native.Commands
{
    /// <summary>
    /// L5 slice B: give, promote/demote replies, votes, auto-commands, MOTD on
    /// join, !grids delete (archive-first) and the extension handlers
    /// (COMMANDS.md section 10). Everything here runs on the game thread from
    /// <see cref="SliceBTick"/> or <see cref="Execute"/>; I/O stays on the worker.
    /// </summary>
    public sealed partial class CommandsPlugin
    {
        private const double GiveMaximum = 1000000;

        private sealed class PendingJoin
        {
            public ulong SteamId;
            public DateTime JoinedUtc;
        }

        private sealed class PendingExtension
        {
            public CommandJob Job;
            public string Kind;
            public DateTime DeadlineUtc;
            public long RootEntityId;
            public HashSet<long> Requested;
            public string Name;
            /// <summary>L5-23: the concealment lease held for !grids delete (0: none).</summary>
            public long LeaseToken;
        }

        private readonly List<PendingJoin> _pendingJoins = new List<PendingJoin>();
        private readonly VoteBook _votes = new VoteBook();
        private readonly AutoSchedule _schedule = new AutoSchedule();
        private readonly object _extensionGate = new object();
        private readonly Queue<KeyValuePair<string, IDictionary<string, object>>> _extensionResults =
            new Queue<KeyValuePair<string, IDictionary<string, object>>>();
        private readonly Dictionary<string, PendingExtension> _pendingExtensions = new Dictionary<string, PendingExtension>();
        private DateTime _nextSecond = DateTime.MinValue;
        private bool _exiting;

        private void SliceBTick()
        {
            LabInjection injection;
            var injected = 0;
            while (injected++ < 8 && _worker.TryTakeInjection(out injection))
            {
                var taken = injection;
                Guard("lab-inject", delegate { Inject(taken); });
            }

            var results = new List<KeyValuePair<string, IDictionary<string, object>>>();
            lock (_extensionGate)
            {
                while (_extensionResults.Count > 0)
                {
                    results.Add(_extensionResults.Dequeue());
                }
            }

            foreach (var result in results)
            {
                var taken = result;
                Guard("extension-result", delegate { ExtensionResult(taken.Key, taken.Value); });
            }

            if (_worker.ExitRequested && !_exiting)
            {
                _exiting = true;
                _worker.Report("exiting", "reason", "vote-restart");
                MySandboxGame.ExitThreadSafe();
                return;
            }

            var now = DateTime.UtcNow;
            if (now < _nextSecond)
            {
                return;
            }

            _nextSecond = now.AddSeconds(1);
            var settings = _worker.Settings;
            Guard("join-motd", delegate { JoinMotds(settings, now); });
            Guard("votes", delegate { Votes(settings); });
            Guard("auto", delegate { Auto(settings, now); });
            Guard("extension-timeouts", delegate { ExtensionTimeouts(now); });
        }

        // ---- internal jobs (scheduler, vote) --------------------------------

        private void SubmitInternal(string actor, string name, string[] args)
        {
            var job = new CommandJob
            {
                RequestId = CommandWorker.NewRequestId(),
                Actor = actor,
                ActorSteamId = 0,
                Command = new ParsedCommand { Name = name, Args = args, Raw = "(" + actor + ") " + name },
                Arguments = args
            };
            _worker.Report("command-received", "requestId", job.RequestId, "actor", actor, "command", name, "origin", actor, "target", string.Empty);
            if (!_worker.TrySubmit(job))
            {
                _worker.Report("internal-dropped", "actor", actor, "command", name);
            }
        }

        private static void Announce(string text)
        {
            Broadcast(text, "Heimdall");
        }

        // ---- MOTD on join ----------------------------------------------------------

        private void QueueJoinMotd(ulong steamId)
        {
            if (_pendingJoins.Count < 256)
            {
                _pendingJoins.Add(new PendingJoin { SteamId = steamId, JoinedUtc = DateTime.UtcNow });
            }
        }

        private void JoinMotds(CommandSettings settings, DateTime now)
        {
            for (var i = _pendingJoins.Count - 1; i >= 0; i--)
            {
                var join = _pendingJoins[i];
                var waited = (now - join.JoinedUtc).TotalSeconds;
                if (!settings.Loaded && waited < 600)
                {
                    continue;
                }

                if (!settings.JoinMotd || settings.Motd.Length == 0 || waited > 600)
                {
                    _pendingJoins.RemoveAt(i);
                    continue;
                }

                MyPlayer player;
                var spawned = MySession.Static.Players.TryGetPlayerBySteamId(join.SteamId, out player) && player.Character != null;
                if (!spawned && waited < settings.JoinWaitSeconds)
                {
                    continue;
                }

                _pendingJoins.RemoveAt(i);
                _worker.Report("motd-sent", "to", join.SteamId.ToString(CultureInfo.InvariantCulture),
                    "trigger", spawned ? "character" : "wait-elapsed");
                Send(join.SteamId, string.Empty, settings.Motd);
            }
        }

        // ---- auto-commands ---------------------------------------------------------

        private void Auto(CommandSettings settings, DateTime now)
        {
            if (!settings.Loaded || !settings.AutoEnabled)
            {
                return;
            }

            var unix = (long)(now - new DateTime(1970, 1, 1, 0, 0, 0, DateTimeKind.Utc)).TotalSeconds;
            foreach (var entry in _schedule.Due(settings.Auto, unix))
            {
                _worker.Report("auto-due", "id", entry.Id, "command", entry.Command);
                SubmitInternal("scheduler", entry.Command, entry.Command == "say" ? new[] { entry.Text } : new string[0]);
            }
        }

        // ---- votes -----------------------------------------------------------------

        private static HashSet<ulong> OnlineSteamIds()
        {
            var online = new HashSet<ulong>();
            foreach (var player in MySession.Static.Players.GetOnlinePlayers())
            {
                online.Add(player.Id.SteamId);
            }

            return online;
        }

        private bool Vote(CommandJob job, out string text, out string detail)
        {
            var settings = _worker.Settings;
            var online = OnlineSteamIds();
            if (job.ActorSteamId == 0 || !online.Contains(job.ActorSteamId))
            {
                text = "Only online players can vote.";
                detail = "not-online";
                return false;
            }

            var kind = job.Target;
            string refused;
            var now = NowMs();
            if (kind == "yes" || kind == "no")
            {
                refused = _votes.Cast(job.ActorSteamId, kind == "yes");
                if (refused != null)
                {
                    text = refused;
                    detail = "no-vote";
                    return false;
                }

                text = "Vote recorded.";
                detail = "cast=" + kind;
                Announce(string.Format(CultureInfo.InvariantCulture, "Vote {0}: {1} yes / {2} no, {3} needed of {4} online.",
                    _votes.Kind, _votes.Yes, _votes.No, VoteBook.Needed(settings, online.Count), online.Count));
                return true;
            }

            refused = _votes.Start(kind, job.ActorSteamId, settings, now);
            if (refused != null)
            {
                text = refused;
                detail = "refused";
                return false;
            }

            Announce(string.Format(CultureInfo.InvariantCulture, "Vote {0} started: type !vote yes or !vote no within {1} s. {2} yes needed of {3} online.",
                kind, settings.DurationSeconds, VoteBook.Needed(settings, online.Count), online.Count));
            _worker.Report("vote-started", "kind", kind, "by", job.Actor, "online", online.Count.ToString(CultureInfo.InvariantCulture));
            text = "Vote started.";
            detail = "started=" + kind;
            return true;
        }

        private void Votes(CommandSettings settings)
        {
            if (!_votes.Active)
            {
                return;
            }

            var online = OnlineSteamIds();
            var state = _votes.Evaluate(settings, online, NowMs());
            if (state == VoteState.Open)
            {
                return;
            }

            var kind = _votes.Kind;
            var yes = _votes.Yes;
            _votes.End(settings, NowMs());
            _worker.Report("vote-ended", "kind", kind, "state", state.ToString(), "yes", yes.ToString(CultureInfo.InvariantCulture),
                "online", online.Count.ToString(CultureInfo.InvariantCulture));
            if (state == VoteState.Passed)
            {
                Announce("Vote " + kind + " passed.");
                SubmitInternal("vote", "vote." + kind, new[]
                {
                    "yes=" + yes.ToString(CultureInfo.InvariantCulture),
                    "online=" + online.Count.ToString(CultureInfo.InvariantCulture)
                });
            }
            else
            {
                Announce("Vote " + kind + " failed.");
            }
        }

        private bool VoteDay(out string text, out string detail)
        {
            var time = _worker.Settings.DayTime;
            MyVisualScriptLogicProvider.SunRotationSetTime(time);
            text = "The vote passed: the sun is set to day.";
            detail = "sun-time=" + time.ToString(CultureInfo.InvariantCulture);
            return true;
        }

        // ---- give --------------------------------------------------------------------

        private static bool Give(CommandJob job, out string text, out string detail)
        {
            var args = job.Command.Args;
            ulong steam;
            ulong.TryParse(job.TargetSubject, NumberStyles.None, CultureInfo.InvariantCulture, out steam);
            var character = CharacterOf(steam);
            if (character == null)
            {
                text = job.Target + " has no character to receive items.";
                detail = "target-has-no-character";
                return false;
            }

            var slash = args[1].IndexOf('/');
            MyDefinitionId id;
            MyPhysicalItemDefinition definition;
            if (slash <= 0 || slash == args[1].Length - 1 ||
                !MyDefinitionId.TryParse("MyObjectBuilder_" + args[1].Substring(0, slash), args[1].Substring(slash + 1), out id) ||
                !MyDefinitionManager.Static.TryGetPhysicalItemDefinition(id, out definition))
            {
                text = "Unknown item '" + args[1] + "'. Use Type/Subtype, for example Ingot/Iron or Component/SteelPlate.";
                detail = "unknown-item";
                return false;
            }

            double amount = 1;
            if (args.Length == 3 &&
                (!double.TryParse(args[2], NumberStyles.Float, CultureInfo.InvariantCulture, out amount) || !(amount > 0) || amount > GiveMaximum))
            {
                text = "Amount must be a number above 0 and at most 1,000,000.";
                detail = "invalid-amount";
                return false;
            }

            var bulk = id.TypeId.ToString().EndsWith("_Ore", StringComparison.Ordinal) || id.TypeId.ToString().EndsWith("_Ingot", StringComparison.Ordinal);
            if (!bulk && Math.Floor(amount) != amount)
            {
                text = "Only ore and ingots take fractional amounts.";
                detail = "invalid-amount";
                return false;
            }

            var inventory = MyEntityExtensions.GetInventory(character, 0);
            var fixedAmount = (MyFixedPoint)amount;
            if (inventory == null || !inventory.CanItemsBeAdded(fixedAmount, id))
            {
                text = job.Target + "'s inventory has no room for that.";
                detail = "no-room";
                return false;
            }

            var builder = MyObjectBuilderSerializer.CreateNewObject(id) as MyObjectBuilder_PhysicalObject;
            if (builder == null)
            {
                text = "That item cannot be created.";
                detail = "not-physical";
                return false;
            }

            inventory.AddItems(fixedAmount, builder);
            text = string.Format(CultureInfo.InvariantCulture, "Gave {0} x {1} to {2}.", amount, args[1], job.Target);
            detail = string.Format(CultureInfo.InvariantCulture, "gave={0};item={1}", amount, id);
            return true;
        }

        // ---- deferred: grids delete, extension handlers, restart vote ----------

        private void Deferred(CommandVerdict verdict)
        {
            var job = verdict.Job;
            string text;
            string detail;
            bool started;
            switch (job.Command.Name)
            {
                case "vote.restart":
                    started = VoteRestart(job, out text, out detail);
                    break;
                case "grids.delete":
                    started = StartDelete(job, out text, out detail);
                    break;
                default:
                    started = CallHandler(verdict, out text, out detail);
                    break;
            }

            if (!started)
            {
                _worker.ReportOutcome(job, false, detail);
            }

            if (!string.IsNullOrEmpty(text))
            {
                // L5-21 (L7-13 live): an invoke or staff run is answered by this first reply,
                // so give it its real status: started (archiving, saving) is ok with that
                // detail as the reason; not started is failed with why. A plugin handler
                // that is still running sends nothing yet and marks its own result later.
                _invokes.MarkStarted(job.RequestId, started, detail);
                Send(job.ActorSteamId, job.RequestId, text);
            }
        }

        private bool VoteRestart(CommandJob job, out string text, out string detail)
        {
            var settings = _worker.Settings;
            Announce("The restart vote passed: saving the world now.");
            var watch = new SaveWatch
            {
                DetailPrefix = "restart-requested;mode=" + settings.RestartMode + ";",
                DurableReply = "Restart vote: world saved and confirmed on disk.",
                ExitAfter = settings.RestartMode == "exit"
            };
            long sentinel = 0;
            foreach (var entity in MyEntities.GetEntities())
            {
                var grid = entity as MyCubeGrid;
                if (grid != null && !grid.Closed && grid.Save && grid.Physics != null)
                {
                    sentinel = grid.EntityId;
                    break;
                }
            }

            if (sentinel == 0)
            {
                text = "Restart vote: nothing can prove the save reached disk; not restarting.";
                detail = "no-sentinel-entity";
                return false;
            }

            watch.SentinelEntity = sentinel;
            return StartSave(job, watch, out text, out detail);
        }

        private static MyCubeGrid FindGrid(string key, out string error)
        {
            error = null;
            long id;
            MyEntity entity;
            if (long.TryParse(key, NumberStyles.AllowLeadingSign, CultureInfo.InvariantCulture, out id) &&
                MyEntities.TryGetEntityById(id, out entity))
            {
                var byId = entity as MyCubeGrid;
                if (byId != null && !byId.Closed)
                {
                    return byId;
                }
            }

            MyCubeGrid found = null;
            var matches = 0;
            foreach (var candidate in MyEntities.GetEntities())
            {
                var named = candidate as MyCubeGrid;
                if (named != null && !named.Closed && string.Equals(named.DisplayName, key, StringComparison.OrdinalIgnoreCase))
                {
                    found = named;
                    matches++;
                }
            }

            if (matches == 1)
            {
                return found;
            }

            error = matches == 0 ? "No grid matches '" + key + "'." : "More than one grid is named '" + key + "'; use the entity ID.";
            return null;
        }

        /// <summary>The physical group of a grid, and whether anyone is seated in it.</summary>
        private static List<MyCubeGrid> Group(MyCubeGrid grid, out bool occupied)
        {
            occupied = false;
            var group = new List<IMyCubeGrid>();
            MyAPIGateway.GridGroups.GetGroup(grid, GridLinkTypeEnum.Physical, group);
            var members = new List<MyCubeGrid>();
            foreach (var member in group)
            {
                var cube = member as MyCubeGrid;
                if (cube == null || cube.Closed)
                {
                    continue;
                }

                members.Add(cube);
                foreach (var block in cube.GetFatBlocks())
                {
                    var seat = block as MyShipController;
                    if (seat != null && seat.Pilot != null)
                    {
                        occupied = true;
                    }
                }
            }

            return members;
        }

        private static HashSet<long> Ids(List<MyCubeGrid> grids)
        {
            var ids = new HashSet<long>();
            foreach (var grid in grids)
            {
                ids.Add(grid.EntityId);
            }

            return ids;
        }

        private bool StartDelete(CommandJob job, out string text, out string detail)
        {
            string error;
            var grid = FindGrid(job.Target, out error);
            if (grid == null)
            {
                text = error;
                detail = "unknown-grid";
                return false;
            }

            bool occupied;
            var group = Group(grid, out occupied);
            if (occupied)
            {
                text = "Someone is seated in that grid group; nothing was deleted.";
                detail = "occupied";
                return false;
            }

            var archiver = Extensions.Archiver();
            if (archiver == null)
            {
                text = "No verified archive is possible on this server (no archiver registered); nothing was deleted.";
                detail = "no-archiver";
                _worker.Report("grids-delete-refused", "requestId", job.RequestId, "reason", detail,
                    "grid", grid.EntityId.ToString(CultureInfo.InvariantCulture));
                return false;
            }

            // L5-23 (CONCEALMENT.md 5.2): a lease without reveal from before the archive until
            // the removal (the grids close, which ends it), or any refusal, failure or timeout.
            // A leased group never conceals, so the archive and the close see it as it is.
            long lease = 0;
            var conceal = ConcealSlot.Current();
            if (conceal != null)
            {
                lease = conceal.Lease(grid.EntityId, "grids-delete", ConcealSlot.DeleteLeaseSeconds(Extensions.DeadlineSeconds));
                if (lease == 0)
                {
                    text = "Concealment could not hold that grid group; nothing was deleted.";
                    detail = "conceal-lease-failed";
                    _worker.Report("grids-delete-refused", "requestId", job.RequestId, "reason", detail,
                        "grid", grid.EntityId.ToString(CultureInfo.InvariantCulture));
                    return false;
                }

                _worker.Report("conceal-leased", "requestId", job.RequestId, "grid", grid.EntityId.ToString(CultureInfo.InvariantCulture),
                    "concealed", conceal.IsConcealed(grid.EntityId) ? "true" : "false");
            }

            var ids = Ids(group);
            var request = new Dictionary<string, object>();
            request["schema"] = Extensions.ArchiveRequestSchema;
            request["requestId"] = job.RequestId;
            request["actor"] = job.Actor;
            request["reason"] = "grids-delete";
            request["linkType"] = "Physical";
            request["rootEntityId"] = grid.EntityId;
            request["gridEntityIds"] = new List<long>(ids).ToArray();
            Track(new PendingExtension
            {
                Job = job,
                Kind = "archive",
                DeadlineUtc = DateTime.UtcNow.AddSeconds(Extensions.DeadlineSeconds),
                RootEntityId = grid.EntityId,
                Requested = ids,
                Name = grid.DisplayName,
                LeaseToken = lease
            });
            _worker.Report("archive-requested", "requestId", job.RequestId, "grids", ids.Count.ToString(CultureInfo.InvariantCulture),
                "root", grid.EntityId.ToString(CultureInfo.InvariantCulture));
            var requestId = job.RequestId;
            archiver(request, delegate(IDictionary<string, object> result) { Complete(requestId, result); });
            text = "Archiving " + grid.DisplayName + " (" + ids.Count + " grid(s)) before deleting it.";
            detail = "archiving";
            return true;
        }

        private bool CallHandler(CommandVerdict verdict, out string text, out string detail)
        {
            var job = verdict.Job;
            var handler = Extensions.Handler(job.Command.Name);
            if (handler == null)
            {
                text = "!" + job.Command.Name.Replace('.', ' ') + " is not available on this server.";
                detail = "no-handler";
                return false;
            }

            MyPlayer player;
            long identity = 0;
            if (job.ActorSteamId != 0 && MySession.Static.Players.TryGetPlayerBySteamId(job.ActorSteamId, out player))
            {
                identity = player.Identity.IdentityId;
            }

            var request = new Dictionary<string, object>();
            request["schema"] = Extensions.RequestSchema;
            request["requestId"] = job.RequestId;
            request["command"] = job.Command.Name;
            request["actor"] = job.Actor;
            request["actorSteamId"] = job.ActorSteamId.ToString(CultureInfo.InvariantCulture);
            request["actorIdentityId"] = identity.ToString(CultureInfo.InvariantCulture);
            request["rank"] = verdict.Rank;
            request["arguments"] = job.Command.Args;
            request["target"] = job.Target;
            request["targetSubject"] = job.TargetSubject;
            Track(new PendingExtension { Job = job, Kind = "handler", DeadlineUtc = DateTime.UtcNow.AddSeconds(Extensions.DeadlineSeconds) });
            var requestId = job.RequestId;
            handler(request, delegate(IDictionary<string, object> result) { Complete(requestId, result); });
            text = null;
            detail = "handler-called";
            return true;
        }

        private void Track(PendingExtension pending)
        {
            lock (_extensionGate)
            {
                _pendingExtensions[pending.Job.RequestId] = pending;
            }
        }

        /// <summary>Any thread, exactly once per call (later calls are ignored).</summary>
        private void Complete(string requestId, IDictionary<string, object> result)
        {
            lock (_extensionGate)
            {
                if (_extensionResults.Count < 256)
                {
                    _extensionResults.Enqueue(new KeyValuePair<string, IDictionary<string, object>>(requestId, result));
                }
            }
        }

        private void ExtensionResult(string requestId, IDictionary<string, object> result)
        {
            PendingExtension pending;
            lock (_extensionGate)
            {
                if (!_pendingExtensions.TryGetValue(requestId, out pending))
                {
                    _worker.Report("extension-late-result-ignored", "requestId", requestId);
                    return;
                }

                _pendingExtensions.Remove(requestId);
            }

            var job = pending.Job;
            if (pending.Kind == "handler")
            {
                var ok = Extensions.Flag(result, "ok");
                var detail = Extensions.Text(result, "detail", 500);
                _worker.ReportOutcome(job, ok, detail.Length > 0 ? detail : (ok ? "ok" : "failed"));
                _invokes.Mark(job.RequestId, ok ? "ok" : "failed", detail, null);
                var reply = Extensions.Text(result, "reply", 2000);
                Send(job.ActorSteamId, job.RequestId, reply.Length > 0 ? reply : (ok ? "Done." : "Failed."));
                return;
            }

            FinishDelete(pending, result);
        }

        private void FinishDelete(PendingExtension pending, IDictionary<string, object> result)
        {
            var job = pending.Job;
            var archiveId = Extensions.Text(result, "archiveId", 128);
            var refused = Extensions.ArchiveRefusal(result, pending.Requested);
            MyCubeGrid root = null;
            List<MyCubeGrid> group = null;
            if (refused == null)
            {
                MyEntity entity;
                root = MyEntities.TryGetEntityById(pending.RootEntityId, out entity) ? entity as MyCubeGrid : null;
                var occupied = false;
                group = root == null || root.Closed ? null : Group(root, out occupied);
                if (group == null)
                {
                    refused = "grid-gone";
                }
                else if (occupied)
                {
                    refused = "occupied";
                }
                else if (!Ids(group).SetEquals(pending.Requested))
                {
                    refused = "group-changed";
                }
                else if (Sandbox.Game.Screens.Helpers.MyAsyncSaving.InProgress)
                {
                    refused = "save-in-progress";
                }
            }

            _worker.Report("archive-result", "requestId", job.RequestId, "archiveId", archiveId,
                "verified", Extensions.Flag(result, "verified") ? "true" : "false", "refused", refused ?? string.Empty,
                "detail", Extensions.Text(result, "detail", 300));
            if (refused != null)
            {
                ReleaseLease(pending);
                _worker.ReportOutcome(job, false, "not-deleted;" + refused + (archiveId.Length > 0 ? ";archive=" + archiveId : string.Empty));
                Send(job.ActorSteamId, job.RequestId, "Not deleted (" + refused + ").");
                return;
            }

            foreach (var grid in group)
            {
                grid.Close();
            }

            // Closing the grids ends the lease; releasing it too leaves nothing behind.
            ReleaseLease(pending);

            var ids = new List<long>(pending.Requested).ToArray();
            var watch = new SaveWatch
            {
                Entities = ids,
                ExpectAbsent = true,
                DetailPrefix = "deleted=" + ids.Length + ";archive=" + archiveId + ";",
                DurableReply = "Deleted " + pending.Name + " (" + ids.Length + " grid(s)); archive " + archiveId + "; removal confirmed on disk."
            };
            _worker.Report("grids-deleted", "requestId", job.RequestId, "archiveId", archiveId, "grids", ids.Length.ToString(CultureInfo.InvariantCulture));
            string text;
            string detail;
            if (!StartSave(job, watch, out text, out detail))
            {
                _worker.ReportOutcome(job, false, "deleted-unconfirmed;" + detail + ";archive=" + archiveId);
            }

            Send(job.ActorSteamId, job.RequestId, "Archive " + archiveId + " verified; deleted. " + text);
        }

        private void ExtensionTimeouts(DateTime now)
        {
            var expired = new List<PendingExtension>();
            lock (_extensionGate)
            {
                foreach (var pending in _pendingExtensions.Values)
                {
                    if (now > pending.DeadlineUtc)
                    {
                        expired.Add(pending);
                    }
                }

                foreach (var pending in expired)
                {
                    _pendingExtensions.Remove(pending.Job.RequestId);
                }
            }

            foreach (var pending in expired)
            {
                var detail = pending.Kind == "archive" ? "not-deleted;archive-timeout" : "handler-timeout";
                ReleaseLease(pending);
                _worker.ReportOutcome(pending.Job, false, detail);
                _invokes.MarkStarted(pending.Job.RequestId, false, detail);
                Send(pending.Job.ActorSteamId, pending.Job.RequestId, "Timed out (" + detail + ").");
            }
        }

        private void ReleaseLease(PendingExtension pending)
        {
            if (pending.LeaseToken == 0)
            {
                return;
            }

            var token = pending.LeaseToken;
            pending.LeaseToken = 0;
            var conceal = ConcealSlot.Current();
            var released = conceal != null && conceal.Release(token);
            _worker.Report("conceal-released", "requestId", pending.Job.RequestId, "released", released ? "true" : "false");
        }

        // ---- lab-only injection ----------------------------------------------------

        private static readonly MethodInfo ChatReceived = typeof(MyMultiplayerBase).GetMethod(
            "OnChatMessageReceived_Server", BindingFlags.Static | BindingFlags.NonPublic | BindingFlags.Public);

        /// <summary>
        /// HEIMDALL_COMMANDS_LAB_INJECT only. "chat" calls Keen's real
        /// <c>MyMultiplayerBase.OnChatMessageReceived_Server(ChatMsg)</c> with a
        /// scripted message, so the player path runs through the installed
        /// prefix exactly as a client's message would. Only '!' text is accepted
        /// and only while the prefix is installed: the original method (which
        /// expects a network sender) never runs for an injected message.
        /// "join" calls the plugin's own join handler.
        /// </summary>
        private void Inject(LabInjection injection)
        {
            if (injection.Kind == "chat")
            {
                if (_harmony == null || ChatReceived == null || injection.Author == 0 || !CommandParser.IsCommand(injection.Text))
                {
                    _worker.Report("lab-inject-refused", "file", injection.File,
                        "reason", _harmony == null ? "prefix-not-installed" : (ChatReceived == null ? "method-missing" : "not-a-command"));
                    return;
                }

                var message = new ChatMsg
                {
                    Text = injection.Text,
                    Author = injection.Author,
                    Channel = (byte)ChatChannel.Global,
                    TargetId = 0
                };
                _worker.Report("lab-injected", "file", injection.File, "kind", "chat",
                    "author", injection.Author.ToString(CultureInfo.InvariantCulture), "text", injection.Text);
                ChatReceived.Invoke(null, new object[] { message });
                return;
            }

            // L5-15 (L9-01 #1 live): a client's chat event. "text" is "<networkSender> <message>";
            // the ChatMsg names "author". Keen's own MyEventContext.Set (what its network layer
            // does before raising a client's event) makes the sender the event's sender, so the
            // installed prefix sees exactly what a modified client's message looks like.
            if (injection.Kind == "chat-from")
            {
                var space = (injection.Text ?? string.Empty).IndexOf(' ');
                ulong sender;
                if (_harmony == null || ChatReceived == null || injection.Author == 0 || space <= 0 ||
                    !ulong.TryParse(injection.Text.Substring(0, space), NumberStyles.None, CultureInfo.InvariantCulture, out sender) ||
                    !CommandParser.IsCommand(injection.Text.Substring(space + 1)))
                {
                    _worker.Report("lab-inject-refused", "file", injection.File, "reason", "chat-from-shape");
                    return;
                }

                var forged = new ChatMsg
                {
                    Text = injection.Text.Substring(space + 1),
                    Author = injection.Author,
                    Channel = (byte)ChatChannel.Global,
                    TargetId = 0
                };
                var current = typeof(VRage.Network.MyEventContext).GetField("m_current", BindingFlags.Static | BindingFlags.NonPublic | BindingFlags.Public);
                var set = typeof(VRage.Network.MyEventContext).GetMethod("Set", BindingFlags.Static | BindingFlags.NonPublic | BindingFlags.Public);
                if (current == null || set == null)
                {
                    _worker.Report("lab-inject-refused", "file", injection.File, "reason", "event-context-missing");
                    return;
                }

                var previous = current.GetValue(null);
                try
                {
                    set.Invoke(null, new object[] { new VRage.Network.EndpointId(sender), null, false });
                    var context = VRage.Network.MyEventContext.Current;
                    _worker.Report("lab-injected", "file", injection.File, "kind", "chat-from",
                        "sender", sender.ToString(CultureInfo.InvariantCulture), "author", injection.Author.ToString(CultureInfo.InvariantCulture),
                        "contextValid", context.IsValid ? "true" : "false", "local", context.IsLocallyInvoked ? "true" : "false",
                        "contextSender", context.Sender.Value.ToString(CultureInfo.InvariantCulture), "text", forged.Text);
                    ChatReceived.Invoke(null, new object[] { forged });
                }
                finally
                {
                    current.SetValue(null, previous);
                }

                return;
            }

            // Slice D: plain (non-'!') chat. Keen's original method cannot run
            // for a message with no network sender, so this calls the same
            // decision the prefix makes (OnPlayerChat: mute check, bus post) and
            // reports whether Keen would have broadcast the line locally.
            if (injection.Kind == "plain")
            {
                if (injection.Author == 0 || string.IsNullOrEmpty(injection.Text) || CommandParser.IsCommand(injection.Text))
                {
                    _worker.Report("lab-inject-refused", "file", injection.File, "reason", "not-plain-chat");
                    return;
                }

                var broadcast = OnPlayerChat(injection.Author, injection.Text, (byte)ChatChannel.Global);
                _worker.Report("lab-plain", "file", injection.File, "author", injection.Author.ToString(CultureInfo.InvariantCulture),
                    "text", injection.Text, "localBroadcast", broadcast ? "true" : "false");
                return;
            }

            if (injection.Kind == "join" && injection.Author != 0)
            {
                _worker.Report("lab-injected", "file", injection.File, "kind", "join",
                    "author", injection.Author.ToString(CultureInfo.InvariantCulture));
                // Slice E: a scripted player is never in GetOnlinePlayers, so the
                // presence list carries it from the lab set (named by "text").
                NotePresenceJoin(injection.Author, string.IsNullOrEmpty(injection.Text) ? "lab" : injection.Text);
                OnClientJoined(injection.Author, "lab");
                return;
            }

            if (injection.Kind == "kits")
            {
                _worker.Report("lab-injected", "file", injection.File, "kind", "kits", "text", injection.Text);
                LabKits(injection.Text);
                return;
            }

            if (injection.Kind == "pve")
            {
                _worker.Report("lab-injected", "file", injection.File, "kind", "pve", "text", injection.Text);
                LabPve(injection.Text);
                return;
            }

            if (injection.Kind == "respawn")
            {
                _worker.Report("lab-injected", "file", injection.File, "kind", "respawn", "text", injection.Text);
                LabRespawn(injection.Text);
                return;
            }

            if (injection.Kind == "leave" && injection.Author != 0)
            {
                _worker.Report("lab-injected", "file", injection.File, "kind", "leave",
                    "author", injection.Author.ToString(CultureInfo.InvariantCulture));
                OnClientLeft(injection.Author, MyChatMemberStateChangeEnum.Left);
                return;
            }

            _worker.Report("lab-inject-refused", "file", injection.File, "reason", "unknown-kind");
        }
    }
}
