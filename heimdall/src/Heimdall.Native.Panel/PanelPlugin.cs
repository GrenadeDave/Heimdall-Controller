using System;
using System.Collections.Generic;
using System.Globalization;
using System.Security.Cryptography;
using Heimdall.Sdk;
using HeimdallClient;
using Sandbox.Game.Entities;
using Sandbox.Game.World;
using Sandbox.ModAPI;
using VRage.Game.ModAPI;
using VRage.ModAPI;
using VRage.Plugins;
using VRageMath;

namespace Heimdall.Native.Panel
{
    /// <summary>
    /// The server half of the Heimdall player panel (lane L7).
    ///
    /// <code>
    /// client mod ──(secure channel 18515, HeimdallPanelMessage request)──▶ OnMessage (game thread)
    ///   decode → PanelGate (sequence, rate, in-flight) → Commands invoke slot
    ///     Commands: cooldown → Controller authorize (audit row) → our SDK handler
    ///       handler: re-check ownership now, read or act, keep the rows by requestId,
    ///                reply with a short text (the audit outcome)
    ///     Commands → callback(status, text, requestId)
    ///   → attach the rows → HeimdallPanelMessage response ──▶ client
    /// </code>
    ///
    /// Every panel action is also an ordinary SDK chat command
    /// (<c>!panel grids</c>, <c>!panel ping &lt;id&gt;</c>, <c>!panel profile &lt;id&gt;</c>),
    /// so a player without the mod has the same features as text, under the
    /// same ranks, cooldowns and audit.
    ///
    /// The plugin keeps no store of its own: grids come from the engine, ranks,
    /// cooldowns and the audit log from Commands and the Controller.
    /// </summary>
    public sealed partial class PanelPlugin : IPlugin
    {
        public const string Version = "0.2.0";
        private const string ReportVariable = "HEIMDALL_PANEL_REPORT";
        private const string InjectVariable = "HEIMDALL_PANEL_LAB_INJECT";
        private const string LabPingVariable = "HEIMDALL_PANEL_LAB_PING_SECONDS";
        private const string InvokeSlot = "heimdall.sdk.v1.invoke";
        private const long ResultKeepMs = 30000;
        private const int MaxInboundPerFrame = 16;
        private const int MaxResults = 256;

        private readonly List<IDisposable> _registrations = new List<IDisposable>();
        private readonly PanelGate _gate = new PanelGate();
        private readonly Queue<Inbound> _inbound = new Queue<Inbound>();
        private readonly PanelInbox _inbox = new PanelInbox();
        private readonly PanelNoise _noise = new PanelNoise();
        private readonly List<PanelNoise.Quieted> _quieted = new List<PanelNoise.Quieted>();
        private readonly Dictionary<string, Stored> _results = new Dictionary<string, Stored>(StringComparer.Ordinal);
        private readonly List<Ping> _pings = new List<Ping>();
        private PanelReport _report;
        private Action<ushort, byte[], ulong, bool> _handler;
        private MySession _hookedSession;
        private int _pingSeconds = PanelDefaults.PingSeconds;
        private bool _readyReported;

        private sealed class Inbound
        {
            public ulong Sender;
            public byte[] Data;
            public bool Lab;
            public string LabFile;
            /// <summary>Holds a place in <see cref="_inbox"/> (network frames do; lab entries don't).</summary>
            public bool Counted;
        }

        private sealed class Stored
        {
            public PanelResponse Response;
            public long AtMs;
        }

        private sealed class Ping
        {
            public long Identity;
            public long GridId;
            public int Hash;
            public long ExpiresMs;
        }

        public void Init(object gameInstance)
        {
            // Lab switches are inert in a release build (L1's LabSwitch, L5-07 INFO).
            _report = new PanelReport(Environment.GetEnvironmentVariable(ReportVariable), Heimdall.Native.Destination.LabSwitch.Get(InjectVariable));
            int seconds;
            if (_report.LabInject && int.TryParse(Heimdall.Native.Destination.LabSwitch.Get(LabPingVariable), NumberStyles.None, CultureInfo.InvariantCulture, out seconds)
                && seconds >= 5 && seconds <= 3600)
            {
                _pingSeconds = seconds;
            }

            // In memory only: no I/O, valid in either load order with Commands.
            _registrations.Add(HeimdallCommands.Register(new CommandInfo(PanelDefaults.PluginWord, "grids")
            {
                Usage = "!panel grids",
                Summary = "List the grids you own: blocks, distance, power, beacon.",
                CooldownSeconds = PanelDefaults.GridsCooldownSeconds
            }, Grids));
            _registrations.Add(HeimdallCommands.Register(new CommandInfo(PanelDefaults.PluginWord, "ping")
            {
                Usage = "!panel ping <gridId>",
                Summary = "Mark one of your grids with a temporary GPS (5 minutes).",
                CooldownSeconds = PanelDefaults.PingCooldownSeconds
            }, PingGrid));
            _registrations.Add(HeimdallCommands.Register(new CommandInfo(PanelDefaults.PluginWord, "profile")
            {
                Usage = "!panel profile <gridId>",
                Summary = "Grid info for one of your grids (blocks and PCU by type, owner, size, power, speed, distance).",
                CooldownSeconds = PanelDefaults.ProfileCooldownSeconds
            }, ProfileGrid));
            LoadSwitches();
            RegisterShipCommands();
            RegisterPageCommands();
            RegisterKitCommands();
            RegisterGamesCommands();
            RegisterWelcomeCommands();
            RegisterAdminCommands();
            _report.Write("plugin-init", "version", Version, "commandsHost", HeimdallCommands.HostPresent,
                "labInject", _report.LabInject ? "ON" : "off", "labBuild", Heimdall.Native.Destination.LabSwitch.Compiled, "pingSeconds", _pingSeconds, "channel", (int)HeimdallPanelMessage.Channel);
        }

        public void Update()
        {
            try
            {
                Tick();
            }
            catch (Exception error)
            {
                _report.Write("tick-error", "error", error.GetType().Name, "message", error.Message);
            }
        }

        public void Dispose()
        {
            Unhook();
            foreach (var registration in _registrations)
            {
                registration.Dispose();
            }

            _registrations.Clear();
            if (_report != null)
            {
                _report.Dispose();
            }
        }

        private void Tick()
        {
            var session = MySession.Static;
            if (session == null || !session.Ready || MyAPIGateway.Multiplayer == null)
            {
                return;
            }

            if (!ReferenceEquals(session, _hookedSession))
            {
                Unhook();
                _handler = OnMessage;
                MyAPIGateway.Multiplayer.RegisterSecureMessageHandler(HeimdallPanelMessage.Channel, _handler);
                _hookedSession = session;
                _pings.Clear();
                _results.Clear();
                ResetShipJobs();
                ResetPages();
                ResetKits();
            }

            if (!_readyReported)
            {
                _readyReported = true;
                RefreshSwitches(true);
                _report.Write("session-ready", "channel", (int)HeimdallPanelMessage.Channel, "invokeSlot", InvokeAvailable() ? "present" : "missing",
                    "commandsHost", HeimdallCommands.HostPresent);
            }

            if (_report.LabInject)
            {
                Dictionary<string, object> entry;
                for (var i = 0; i < 4 && _report.TryTakeInjected(out entry); i++)
                {
                    LabEntry(entry);
                }
            }

            // L7-14: answers from L8's slot, called on pool threads.
            DrainGameThread();

            for (var i = 0; i < MaxInboundPerFrame && _inbound.Count > 0; i++)
            {
                var message = _inbound.Dequeue();
                if (message.Counted)
                {
                    _inbox.Leave(message.Sender);
                }

                try
                {
                    Handle(message);
                }
                catch (Exception error)
                {
                    _report.Write("step-error", "step", "handle", "error", error.GetType().Name, "message", error.Message);
                }
            }

            ReportQuieted(NowMs());
            ExpirePings();
            ExpireResults();
            ShipTick();
        }

        /// <summary>L7-09: one line per held-back burst, with how many lines it stood for.</summary>
        private void ReportQuieted(long nowMs)
        {
            if (_noise.Keys > 0)
            {
                _noise.Expire(nowMs, _quieted);
            }

            foreach (var quieted in _quieted)
            {
                _report.Write("report-quieted", "sender", quieted.Sender, "kind", quieted.Kind, "held", quieted.Held, "forMs", quieted.ForMs);
            }

            _quieted.Clear();
        }

        /// <summary>
        /// L7-09: whether a refusal line for this sender should be written now. Lab
        /// entries always are; a flooding client's repeats are counted instead.
        /// </summary>
        private bool Loud(Inbound message, string kind, long nowMs)
        {
            return message.Lab || _noise.Allow(Id(message.Sender), kind, nowMs, _quieted);
        }

        private void Unhook()
        {
            if (_handler != null && MyAPIGateway.Multiplayer != null)
            {
                try
                {
                    MyAPIGateway.Multiplayer.UnregisterSecureMessageHandler(HeimdallPanelMessage.Channel, _handler);
                }
                catch (Exception)
                {
                }
            }

            _handler = null;
            _hookedSession = null;
        }

        // ---- inbound ------------------------------------------------------

        /// <summary>
        /// The engine calls this on the game thread with the network-authenticated
        /// sender. Only queue here: decoding and admission run in the tick.
        /// </summary>
        private void OnMessage(ushort channel, byte[] data, ulong sender, bool fromServer)
        {
            if (channel != HeimdallPanelMessage.Channel || fromServer || sender == 0 || data == null)
            {
                return;
            }

            // L7-09: at most PanelInbox.MaxPerSender frames waiting per Steam ID, so one
            // client can't fill the shared queue; its excess is dropped here, unanswered.
            var refusal = _inbox.TryEnter(sender);
            if (refusal != InboxRefusal.None)
            {
                if (_noise.Allow(Id(sender), "inbound-" + PanelInbox.Code(refusal), NowMs(), _quieted))
                {
                    _report.Write("inbound-full", "sender", Id(sender), "reason", PanelInbox.Code(refusal),
                        "queued", _inbox.Queued(sender), "total", _inbox.Total);
                }

                return;
            }

            _inbound.Enqueue(new Inbound { Sender = sender, Data = data, Counted = true });
        }

        private void Handle(Inbound message)
        {
            RefreshSwitches(false);
            uint sequence;
            string op;
            string[] args;
            if (!HeimdallPanelMessage.TryDecodeRequest(message.Data, out sequence, out op, out args))
            {
                // Nothing to answer: we cannot trust the sequence of a frame we cannot read.
                if (Loud(message, "malformed", NowMs()))
                {
                    _report.Write("request-refused", "sender", Id(message.Sender), "reason", "malformed", "bytes", message.Data.Length, "lab", message.Lab);
                }

                return;
            }

            // A client numbers from 1 each session; sequence 1 with nothing in flight starts afresh.
            if (sequence == 1 && _gate.InFlight(message.Sender) == 0)
            {
                _gate.Reset(message.Sender);
            }

            var now = NowMs();
            var refusal = _gate.Admit(message.Sender, sequence, op, now);
            // L7-09: every admitted request is written; repeated refusals are counted instead.
            var loud = refusal == GateRefusal.None || Loud(message, "refused-" + PanelGate.Code(refusal), now);
            if (loud)
            {
                _report.Write("request-received", "sender", Id(message.Sender), "sequence", (long)sequence, "op", op, "args", string.Join(" ", args),
                    "admitted", refusal == GateRefusal.None, "reason", PanelGate.Code(refusal), "lab", message.Lab, "file", message.LabFile ?? string.Empty);
            }

            if (refusal != GateRefusal.None)
            {
                Respond(message, sequence, new PanelResponse { Op = PanelGate.KnownOp(op) ? op : "error", Status = "refused", Text = RefusalText(refusal), Meta = "reason=" + PanelGate.Code(refusal) }, !loud);
                return;
            }

            if (op == HeimdallPanelMessage.OpKitIcon)
            {
                // A public catalog picture: answered here, no command and no audit row.
                _gate.Done(message.Sender);
                Respond(message, sequence, KitIconResponse(args));
                return;
            }

            // L7-13: L5-19's staff slots (caps and items are read here; a run goes to Commands' own path).
            if (HandleStaff(message, sequence, op, args, now) || HandleRun(message, sequence, op, args, now))
            {
                return;
            }

            var wireName = PanelDefaults.WireName(op);
            if (op == HeimdallPanelMessage.OpGamesCmd)
            {
                // L7-14: a play view's button runs L8's own arcade command, as if typed in chat.
                string[] rest;
                wireName = PanelDefaults.ArcadeCommand(args, out rest);
                if (wireName == null)
                {
                    _gate.Done(message.Sender);
                    Respond(message, sequence, new PanelResponse { Op = op, Status = "refused", Text = "The panel sent a game command the server can't read. Update the mod.", Meta = "reason=bad-request" });
                    return;
                }

                args = rest;
            }

            var invoke =AppDomain.CurrentDomain.GetData(InvokeSlot) as Func<IDictionary<string, object>, bool>;
            if (invoke == null)
            {
                _gate.Done(message.Sender);
                Respond(message, sequence, new PanelResponse { Op = op, Status = "unavailable", Text = "This server's Heimdall Commands cannot run panel requests yet.", Meta = "reason=no-invoke-slot" });
                return;
            }

            var admittedAt = now;
            var request = new Dictionary<string, object>();
            request["actorSteamId"] = message.Sender.ToString(CultureInfo.InvariantCulture);
            request["command"] = wireName;
            request["arguments"] = args;
            request["origin"] = "panel";
            request["callback"] = (Action<IDictionary<string, object>>)delegate(IDictionary<string, object> result)
            {
                try
                {
                    Finished(message, sequence, op, admittedAt, result);
                }
                catch (Exception error)
                {
                    _report.Write("step-error", "step", "finished", "error", error.GetType().Name, "message", error.Message);
                }
            };
            bool queued;
            try
            {
                queued = invoke(request);
            }
            catch (Exception error)
            {
                _report.Write("step-error", "step", "invoke", "error", error.GetType().Name, "message", error.Message);
                queued = false;
            }

            if (!queued)
            {
                _gate.Done(message.Sender);
                Respond(message, sequence, new PanelResponse { Op = op, Status = "busy", Text = "The server is busy; try again.", Meta = "reason=not-queued" });
            }
        }

        /// <summary>Commands' terminal answer for one panel request, on the game thread.</summary>
        private void Finished(Inbound message, uint sequence, string op, long admittedAt, IDictionary<string, object> result)
        {
            _gate.Done(message.Sender);
            var requestId = Text(result, "requestId");
            var status = Text(result, "status");
            Stored stored = null;
            if (requestId.Length > 0 && _results.TryGetValue(requestId, out stored))
            {
                _results.Remove(requestId);
            }

            if (_gate.Expired(op, admittedAt, NowMs()))
            {
                // The client stopped waiting long ago; its view may have moved on.
                _report.Write("request-expired", "sender", Id(message.Sender), "sequence", (long)sequence, "requestId", requestId, "status", status);
                return;
            }

            PanelResponse response;
            if (status == HeimdallPanelMessage.StatusOk && stored != null)
            {
                response = stored.Response;
            }
            else
            {
                response = new PanelResponse
                {
                    Op = op,
                    Status = status.Length > 0 ? status : "failed",
                    Text = Text(result, "text"),
                    Meta = "reason=" + HeimdallPanelMessage.MetaValue(Text(result, "reason")) + ";rank=" + HeimdallPanelMessage.MetaValue(Text(result, "rank"))
                        + ";cooldownSeconds=" + HeimdallPanelMessage.MetaValue(Text(result, "cooldownSeconds"))
                };
                PagesFinished(op, response);
            }

            response.Meta = (response.Meta ?? string.Empty) + (requestId.Length > 0 ? ";receipt=" + requestId : string.Empty);
            var rank = Text(result, "rank");
            if (rank.Length > 0 && !response.Meta.Contains("rank="))
            {
                // The actor's rank on every answer: the client shows the Admin page to staff only (cosmetic; Commands decides).
                response.Meta += ";rank=" + HeimdallPanelMessage.MetaValue(rank);
            }

            if (!response.Meta.Contains("pve="))
            {
                // L7-07b: the PvE badge, for where the player stands now (L5-10's slot; none without a body).
                var pve = PveHere(message.Sender);
                if (pve != null)
                {
                    response.Meta += ";pve=" + HeimdallPanelMessage.MetaValue(pve);
                }
            }

            Respond(message, sequence, response);
        }

        private void Respond(Inbound message, uint sequence, PanelResponse response)
        {
            Respond(message, sequence, response, false);
        }

        /// <summary>As above; <paramref name="quiet"/> sends the answer without writing its report line (L7-09).</summary>
        private void Respond(Inbound message, uint sequence, PanelResponse response, bool quiet)
        {
            response.Text = CleanText(response.Text, 2000);
            var bytes = HeimdallPanelMessage.EncodeResponse(sequence, response);
            if (bytes == null)
            {
                bytes = HeimdallPanelMessage.EncodeResponse(sequence, new PanelResponse { Op = response.Op, Status = "failed", Text = "The answer was too large to send.", Meta = "reason=too-large" });
            }

            var digest = Digest(bytes);
            var sent = false;
            if (!message.Lab && bytes != null)
            {
                sent = MyAPIGateway.Multiplayer.SendMessageTo(HeimdallPanelMessage.Channel, bytes, message.Sender, true);
            }

            // The lab has no client: the report carries the decoded answer instead.
            uint echoed;
            PanelResponse decoded;
            if (quiet)
            {
                return;
            }

            var roundTrip = bytes != null && HeimdallPanelMessage.TryDecodeResponse(bytes, out echoed, out decoded) && echoed == sequence;
            _report.Write("response", "sender", Id(message.Sender), "sequence", (long)sequence, "op", response.Op, "status", response.Status,
                "text", message.Lab ? response.Text : "len:" + (response.Text ?? string.Empty).Length, "meta", response.Meta, "rows", response.Rows, "columns", response.Columns,
                "cells", message.Lab ? (object)Head(response.Cells, 512) : null, "bytes", bytes == null ? 0 : bytes.Length, "sha256", digest,
                "roundTrip", roundTrip, "sent", sent, "lab", message.Lab, "file", message.LabFile ?? string.Empty);
        }

        // ---- SDK handlers (game thread, after the rank check and audit) ---

        private void Grids(CommandContext context)
        {
            long identity;
            if (!Identity(context, out identity))
            {
                return;
            }

            int scanned;
            var rows = PanelGrids.Owned(identity, PanelGrids.PlayerPosition(context.ActorSteamId), out scanned);
            var blocks = 0;
            var pcu = 0;
            foreach (var row in rows)
            {
                blocks += row.Blocks;
                pcu += row.Pcu;
            }

            var meta = "grids=" + N(rows.Count) + ";shown=" + N(Math.Min(rows.Count, GridTable.MaxRows)) + ";blocks=" + N(blocks) + ";pcu=" + N(pcu)
                + ";pcuLimit=" + N(PcuLimit(identity)) + ";scanned=" + N(scanned) + ";pingSeconds=" + N(_pingSeconds)
                + ";profileCooldownSeconds=" + N(PanelDefaults.ProfileCooldownSeconds) + ";cleanup=unknown" + ";fix=" + (FixAvailable() ? "1" : "0") + ";games=" + (_gamesOn ? "1" : "0");
            Keep(context.RequestId, new PanelResponse
            {
                Op = HeimdallPanelMessage.OpGrids,
                Status = HeimdallPanelMessage.StatusOk,
                Text = rows.Count == 0 ? "You own no grids on this server." : string.Empty,
                Meta = meta,
                Columns = GridTable.Columns,
                Cells = GridTable.Cells(rows)
            });
            context.Reply(GridTable.ChatText(rows, 8), "grids=" + N(rows.Count) + ";blocks=" + N(blocks));
        }

        private void PingGrid(CommandContext context)
        {
            long identity;
            long entityId;
            if (!Identity(context, out identity))
            {
                return;
            }

            if (!PanelDefaults.TryEntityId(context.Arguments, out entityId))
            {
                context.Fail("Usage: !panel ping <gridId> (the number from !panel grids).", "bad-argument");
                return;
            }

            string refusal;
            var grid = PanelGrids.Find(entityId, identity, out refusal);
            if (grid == null)
            {
                context.Fail(refusal == "grid-gone" ? "That grid no longer exists." : "That grid is not yours.", refusal + ";grid=" + entityId.ToString(CultureInfo.InvariantCulture));
                return;
            }

            // L7-15 (L0): ping never reveals a concealed grid; the marker goes where the grid is.
            var gps = MyAPIGateway.Session.GPS;
            // One marker per grid: pinging again moves it and restarts its timer.
            for (var i = _pings.Count - 1; i >= 0; i--)
            {
                if (_pings[i].Identity == identity && _pings[i].GridId == entityId)
                {
                    RemovePing(gps, _pings[i], "replaced");
                    _pings.RemoveAt(i);
                }
            }

            var mine = _pings.FindAll(p => p.Identity == identity);
            if (mine.Count >= PanelDefaults.MaxPingsPerPlayer)
            {
                var oldest = mine[0];
                RemovePing(gps, oldest, "oldest-dropped");
                _pings.Remove(oldest);
            }

            var name = "Heimdall: " + GridTable.Clean(grid.DisplayName, 40);
            var marker = gps.Create(name, "Pinged from the Heimdall panel. Disappears after " + Duration(_pingSeconds) + ".", grid.PositionComp.WorldAABB.Center, true, true);
            marker.GPSColor = new Color(80, 200, 255);
            marker.DiscardAt = MyAPIGateway.Session.ElapsedPlayTime + TimeSpan.FromSeconds(_pingSeconds);
            gps.AddGps(identity, marker);
            var present = gps.GetGpsList(identity).Exists(g => g.Hash == marker.Hash);
            _pings.Add(new Ping { Identity = identity, GridId = entityId, Hash = marker.Hash, ExpiresMs = NowMs() + _pingSeconds * 1000L });
            _report.Write("ping-added", "identity", identity, "grid", entityId, "hash", marker.Hash, "present", present, "seconds", _pingSeconds);
            Keep(context.RequestId, new PanelResponse
            {
                Op = HeimdallPanelMessage.OpPing,
                Status = HeimdallPanelMessage.StatusOk,
                Text = "Marked " + GridTable.Clean(grid.DisplayName, 40) + " on your HUD for " + Duration(_pingSeconds) + ".",
                Meta = "grid=" + entityId.ToString(CultureInfo.InvariantCulture) + ";seconds=" + N(_pingSeconds) + ";gps=" + N(marker.Hash)
            });
            context.Reply("Marked " + GridTable.Clean(grid.DisplayName, 40) + " on your HUD for " + Duration(_pingSeconds) + ".",
                "pinged;grid=" + entityId.ToString(CultureInfo.InvariantCulture) + ";present=" + (present ? "1" : "0"));
        }

        private void ProfileGrid(CommandContext context)
        {
            long identity;
            long entityId;
            if (!Identity(context, out identity))
            {
                return;
            }

            if (!PanelDefaults.TryEntityId(context.Arguments, out entityId))
            {
                context.Fail("Usage: !panel profile <gridId> (the number from !panel grids).", "bad-argument");
                return;
            }

            string refusal;
            var grid = PanelGrids.Find(entityId, identity, out refusal);
            if (grid == null)
            {
                context.Fail(refusal == "grid-gone" ? "That grid no longer exists." : "You can only profile your own grids.", refusal + ";grid=" + entityId.ToString(CultureInfo.InvariantCulture));
                return;
            }

            string meta;
            var profile = PanelGrids.Profile(grid, identity, out meta, PanelGrids.PlayerPosition(context.ActorSteamId));
            Keep(context.RequestId, new PanelResponse
            {
                Op = HeimdallPanelMessage.OpProfile,
                Status = HeimdallPanelMessage.StatusOk,
                Text = string.Empty,
                Meta = meta + ";grid=" + entityId.ToString(CultureInfo.InvariantCulture) + ";cooldownSeconds=" + N(PanelDefaults.ProfileCooldownSeconds),
                Columns = GridProfile.Columns,
                Cells = profile.Cells()
            });
            _report.Write("profile-done", "identity", identity, "grid", entityId, "meta", meta);
            context.Reply(profile.ChatText(grid.DisplayName), "profiled;grid=" + entityId.ToString(CultureInfo.InvariantCulture) + ";blocks=" + N(profile.Blocks));
        }

        /// <summary>The actor's identity on this world; fails the command when the player has none yet.</summary>
        private static bool Identity(CommandContext context, out long identity)
        {
            identity = context.ActorIdentityId;
            if (identity == 0 && context.ActorSteamId != 0 && MyAPIGateway.Players != null)
            {
                identity = MyAPIGateway.Players.TryGetIdentityId(context.ActorSteamId);
            }

            if (identity == 0)
            {
                context.Fail(context.IsConsole ? "The console owns no grids." : "You have no character on this server yet.", "no-identity");
                return false;
            }

            return true;
        }

        private static int PcuLimit(long identity)
        {
            try
            {
                var found = MySession.Static.Players.TryGetIdentity(identity);
                var limits = found != null ? found.BlockLimits : null;
                // PCU is what is left; PCUBuilt what is used. -1: no PCU limit on this world.
                return limits == null || MySession.Static.Settings.BlockLimitsEnabled == VRage.Game.MyBlockLimitsEnabledEnum.NONE ? -1 : limits.PCU + limits.PCUBuilt;
            }
            catch (Exception)
            {
                return -1;
            }
        }

        private void Keep(string requestId, PanelResponse response)
        {
            if (string.IsNullOrEmpty(requestId))
            {
                return;
            }

            if (_results.Count >= MaxResults)
            {
                ExpireResults(true);
            }

            _results[requestId] = new Stored { Response = response, AtMs = NowMs() };
        }

        private void ExpireResults(bool force = false)
        {
            if (_results.Count == 0)
            {
                return;
            }

            var now = NowMs();
            var old = new List<string>();
            foreach (var pair in _results)
            {
                // Results of chat runs are never claimed; they go after a while.
                if (force || now - pair.Value.AtMs > ResultKeepMs)
                {
                    old.Add(pair.Key);
                }
            }

            foreach (var key in old)
            {
                _results.Remove(key);
            }
        }

        private void ExpirePings()
        {
            if (_pings.Count == 0)
            {
                return;
            }

            var now = NowMs();
            var gps = MyAPIGateway.Session != null ? MyAPIGateway.Session.GPS : null;
            for (var i = _pings.Count - 1; i >= 0; i--)
            {
                if (now >= _pings[i].ExpiresMs)
                {
                    if (gps != null)
                    {
                        RemovePing(gps, _pings[i], "expired");
                    }

                    _pings.RemoveAt(i);
                }
            }
        }

        private void RemovePing(IMyGpsCollection gps, Ping ping, string why)
        {
            try
            {
                gps.RemoveGps(ping.Identity, ping.Hash);
            }
            catch (Exception)
            {
            }

            var present = false;
            try
            {
                present = gps.GetGpsList(ping.Identity).Exists(g => g.Hash == ping.Hash);
            }
            catch (Exception)
            {
            }

            _report.Write("ping-removed", "identity", ping.Identity, "grid", ping.GridId, "hash", ping.Hash, "why", why, "present", present);
        }

        // ---- lab ----------------------------------------------------------

        /// <summary>
        /// Lab only (HEIMDALL_PANEL_LAB_INJECT). With no game client in the lab:
        /// <c>{kind:"own", steamId, grids}</c> binds a test identity to the Steam ID
        /// and gives it that many unowned grids, as a player who built them;
        /// <c>{kind:"request", steamId, sequence, op, args}</c> or
        /// <c>{kind:"raw", steamId, hex}</c> feeds a frame through the same path
        /// as a real client message, and the answer goes to the report.
        /// </summary>
        private void LabEntry(Dictionary<string, object> entry)
        {
            var kind = Text(entry, "kind");
            var file = Text(entry, "file");
            ulong steam;
            if (!ulong.TryParse(Text(entry, "steamId"), NumberStyles.None, CultureInfo.InvariantCulture, out steam) || steam == 0)
            {
                _report.Write("lab-inject-refused", "file", file, "reason", "steamId");
                return;
            }

            if (kind == "own")
            {
                int count;
                int.TryParse(Text(entry, "grids"), NumberStyles.None, CultureInfo.InvariantCulture, out count);
                string detail;
                var identity = Heimdall.Native.Destination.LabIdentity.Bind(steam, "heimdall-panel-lab-" + Text(entry, "steamId").Substring(Math.Max(0, Text(entry, "steamId").Length - 3)), out detail);
                var given = new List<string>();
                if (identity != 0)
                {
                    foreach (var entity in MyEntities.GetEntities())
                    {
                        var grid = entity as MyCubeGrid;
                        if (given.Count >= count || grid == null || grid.Closed || grid.Physics == null || grid.IsPreview || grid.Projector != null)
                        {
                            continue;
                        }

                        var owners = grid.BigOwners;
                        if (owners != null && owners.Count > 0)
                        {
                            continue;
                        }

                        // Only blocks with ownership (terminal blocks) make a grid's owners;
                        // an armour-only grid stays ownerless whatever we do.
                        var ownable = 0;
                        foreach (var block in grid.GetFatBlocks())
                        {
                            if (block is Sandbox.Game.Entities.Cube.MyTerminalBlock)
                            {
                                ownable++;
                            }
                        }

                        if (ownable == 0)
                        {
                            continue;
                        }

                        ((IMyCubeGrid)grid).ChangeGridOwnership(identity, VRage.Game.MyOwnershipShareModeEnum.None);
                        var mine = 0;
                        foreach (var block in grid.GetFatBlocks())
                        {
                            if (block.OwnerId == identity)
                            {
                                mine++;
                            }
                        }

                        given.Add(grid.EntityId.ToString(CultureInfo.InvariantCulture) + ":" + GridTable.Clean(grid.DisplayName, 40) + ":" + N(grid.BlocksCount)
                            + ":owned=" + (mine > 0 ? "1" : "0") + ":big=" + (grid.BigOwners.Contains(identity) ? "1" : "0"));
                    }
                }

                _report.Write("lab-owned", "file", file, "steamId", Id(steam), "identity", identity, "bind", detail, "grids", string.Join("|", given.ToArray()));
                return;
            }

            if (LabShipEntry(kind, file, entry) || LabPageEntry(kind, file, steam, entry) || LabGamesEntry(kind, file, entry) || LabWelcomeEntry(kind, file, entry))
            {
                return;
            }

            byte[] data = null;
            if (kind == "request")
            {
                uint sequence;
                uint.TryParse(Text(entry, "sequence"), NumberStyles.None, CultureInfo.InvariantCulture, out sequence);
                object raw;
                var args = new List<string>();
                if (entry.TryGetValue("args", out raw) && raw is System.Collections.IEnumerable && !(raw is string))
                {
                    foreach (var item in (System.Collections.IEnumerable)raw)
                    {
                        args.Add(Convert.ToString(item, CultureInfo.InvariantCulture));
                    }
                }

                try
                {
                    data = HeimdallPanelMessage.EncodeRequest(sequence, Text(entry, "op"), args.ToArray());
                }
                catch (ArgumentException)
                {
                    data = null;
                }
            }
            else if (kind == "raw")
            {
                data = Hex(Text(entry, "hex"));
            }

            if (data == null)
            {
                _report.Write("lab-inject-refused", "file", file, "reason", "frame");
                return;
            }

            _report.Write("lab-injected", "file", file, "steamId", Id(steam), "bytes", data.Length);
            _inbound.Enqueue(new Inbound { Sender = steam, Data = data, Lab = true, LabFile = file });
        }

        // ---- helpers ------------------------------------------------------

        private static bool InvokeAvailable()
        {
            return AppDomain.CurrentDomain.GetData(InvokeSlot) is Func<IDictionary<string, object>, bool>;
        }

        private static string RefusalText(GateRefusal refusal)
        {
            switch (refusal)
            {
                case GateRefusal.Stale: return "That request is out of date; the panel will refresh.";
                case GateRefusal.RateLimited: return "Slow down a little and try again.";
                case GateRefusal.TooManyInFlight: return "Still working on your last request.";
                case GateRefusal.UnknownOp: return "This server does not offer that panel page yet.";
                default: return "The request could not be read.";
            }
        }

        private static string CleanText(string text, int max)
        {
            var lines = (text ?? string.Empty).Split('\n');
            for (var i = 0; i < lines.Length; i++)
            {
                lines[i] = GridTable.Clean(lines[i], max);
            }

            var joined = string.Join("\n", lines);
            return joined.Length <= max ? joined : joined.Substring(0, max);
        }

        private static string[] Head(string[] cells, int max)
        {
            if (cells == null) return new string[0];
            if (cells.Length <= max) return cells;
            var head = new string[max];
            Array.Copy(cells, head, max);
            return head;
        }

        private static string Digest(byte[] bytes)
        {
            if (bytes == null) return string.Empty;
            using (var sha = SHA256.Create())
            {
                return BitConverter.ToString(sha.ComputeHash(bytes)).Replace("-", string.Empty).ToLowerInvariant();
            }
        }

        private static byte[] Hex(string hex)
        {
            if (string.IsNullOrEmpty(hex) || hex.Length % 2 != 0 || hex.Length > 8192) return null;
            var bytes = new byte[hex.Length / 2];
            for (var i = 0; i < bytes.Length; i++)
            {
                if (!byte.TryParse(hex.Substring(i * 2, 2), NumberStyles.HexNumber, CultureInfo.InvariantCulture, out bytes[i])) return null;
            }

            return bytes;
        }

        private static string Text(IDictionary<string, object> data, string key)
        {
            object value;
            return data != null && data.TryGetValue(key, out value) && value != null ? Convert.ToString(value, CultureInfo.InvariantCulture) : string.Empty;
        }

        private static string Id(ulong steam)
        {
            return steam.ToString(CultureInfo.InvariantCulture);
        }

        private static string Duration(int seconds)
        {
            return seconds % 60 == 0 ? N(seconds / 60) + " min" : N(seconds) + " s";
        }

        private static string N(int value)
        {
            return value.ToString(CultureInfo.InvariantCulture);
        }

        private static long NowMs()
        {
            return DateTime.UtcNow.Ticks / TimeSpan.TicksPerMillisecond;
        }
    }
}
