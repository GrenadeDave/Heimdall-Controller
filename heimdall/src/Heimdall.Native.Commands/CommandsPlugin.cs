using System;
using System.Collections.Generic;
using System.Globalization;
using System.IO;
using System.Reflection;
using System.Security.Cryptography;
using System.Text;
using Heimdall.Native.Destination;
using Sandbox.Engine.Multiplayer;
using Sandbox.Game;
using Sandbox.Game.Entities;
using Sandbox.Game.Entities.Character;
using Sandbox.Game.GameSystems.Chat;
using Sandbox.Game.Gui;
using Sandbox.Game.Multiplayer;
using Sandbox.Game.Screens.Helpers;
using Sandbox.Game.World;
using Sandbox.ModAPI;
using VRage.Game.Entity;
using VRage.Game.ModAPI;
using VRage.ModAPI;
using VRage.Network;
using VRage.Plugins;
using VRage.Utils;
using VRageMath;

namespace Heimdall.Native.Commands
{
    /// <summary>
    /// L5:  admin commands for Keen's dedicated server (-plugin).
    ///
    /// Two chat paths reach it:
    /// <list type="bullet">
    /// <item>Keen Remote API chat (<c>POST /v1/session/chat</c>) runs
    /// <c>MyChatCommandSystem.CanHandle/Handle</c> before it broadcasts. The
    /// plugin answers its public <c>OnUnhandledCommand</c> event for '!' words,
    /// so the message is handled and never broadcast. The actor is the
    /// "console" subject.</item>
    /// <item>Player chat reaches <c>MyMultiplayerBase.OnChatMessageReceived_Server</c>,
    /// which never consults the command system. A Harmony prefix (only on the
    /// pinned engine build) takes '!' messages and skips the broadcast.</item>
    /// </list>
    ///
    /// Game-thread rule: the tick parses, resolves names and executes; every
    /// Controller call, report write and save-evidence read runs on the
    /// <see cref="CommandWorker"/> thread. Every tick step is guarded: a refusal
    /// or a failure is a reply, never an exception out of Update.
    /// </summary>
    public sealed partial class CommandsPlugin : IPlugin, IDisposable
    {
        private const string BridgeVariable = "HEIMDALL_BRIDGE_FILE";
        private const string ReportVariable = "HEIMDALL_COMMANDS_REPORT";
        private const string EngineVariable = "HEIMDALL_COMMANDS_ENGINE";
        private const string InjectVariable = "HEIMDALL_COMMANDS_LAB_INJECT";
        private const string HarmonyId = "heimdall.native.commands";
        private const int MaxInboxPerFrame = 16;
        private const int MaxVerdictsPerFrame = 8;
        private const int MaxInbox = 128;
        private const int SaveTimeoutSeconds = 180;

        internal static volatile CommandsPlugin Instance;

        private static readonly FieldInfo SnapshotFlag =
            typeof(MySession).GetField("m_isSnapshotSaveInProgress", BindingFlags.Instance | BindingFlags.NonPublic);

        private readonly object _inboxGate = new object();
        private readonly Queue<KeyValuePair<ulong, string>> _inbox = new Queue<KeyValuePair<ulong, string>>();
        private readonly Queue<ulong> _joins = new Queue<ulong>();
        private readonly Cooldowns _cooldowns = new Cooldowns();
        /// <summary>L5-15: per-author limits on '!' chat into <see cref="_inbox"/>.</summary>
        private readonly ChatRateGate _chatGate = new ChatRateGate();
        private CommandWorker _worker;
        private MySession _hookedSession;
        private MyChatCommandSystem _commandSystem;
        private MyMultiplayerBase _multiplayer;
        private object _harmony;
        private bool _sessionReported;
        private bool _consoleShapeReported;
        private bool _echoReported;
        private int _tickErrors;
        private readonly SdkHost _sdk = new SdkHost();
        private string _node = string.Empty;
        private long _lastSdkRefreshMs = long.MinValue;
        private long _lastClusterMs = long.MinValue;

        public void Init(object gameInstance)
        {
            Instance = this;
            var report = Environment.GetEnvironmentVariable(ReportVariable);
            var bridgePath = Environment.GetEnvironmentVariable(BridgeVariable);
            string reason;
            var credential = BridgeCredential.Load(bridgePath, out reason);
            var inject = Environment.GetEnvironmentVariable(InjectVariable);
            _worker = new CommandWorker(credential, null, report, inject);
            _labMode = !string.IsNullOrEmpty(inject);
            _node = credential != null ? credential.Node : string.Empty;
            _sdk.Install(typeof(CommandsPlugin).Assembly.GetName().Version.ToString());
            InstallInvoke();
            _worker.Publish = _sdk.Publish;
            _worker.Start();
            InitChat(credential, bridgePath);
            InitRespawn(bridgePath);
            InstallKits(bridgePath);
            InstallWelcome(bridgePath);
            InstallStaff();
            InstallPve();
            InstallPanel();
            _worker.Report("plugin-init",
                "assembly", typeof(CommandsPlugin).Assembly.GetName().Version.ToString(),
                "bridge", credential != null ? "loaded" : (reason ?? "bridge-file-missing"),
                "node", credential != null ? credential.Node : string.Empty,
                "labInject", string.IsNullOrEmpty(inject) ? "off" : "ON (lab only)");
        }

        public void Update()
        {
            try
            {
                Tick();
            }
            catch (Exception error)
            {
                // Never let a command take the game loop down.
                _tickErrors++;
                if (_tickErrors <= 20 && _worker != null)
                {
                    _worker.Report("tick-error", "type", error.GetType().Name, "message", CommandWorker.Truncate(error.Message, 300));
                }
            }
        }

        public void Dispose()
        {
            try
            {
                Unhook();
                UninstallInvoke();
                UninstallKits();
                UninstallWelcome();
                UninstallStaff();
                UninstallPve();
                UninstallPanel();
                _sdk.Uninstall();
            }
            catch (Exception)
            {
            }

            try
            {
                DisposeChat();
            }
            catch (Exception)
            {
            }

            if (_worker != null)
            {
                _worker.Report("plugin-dispose");
                _worker.Dispose();
                _worker = null;
            }

            Instance = null;
        }

        // ---- hooks ---------------------------------------------------------

        private void Tick()
        {
            var session = MySession.Static;
            if (session == null || !session.Ready || _worker == null)
            {
                return;
            }

            if (!ReferenceEquals(session, _hookedSession))
            {
                Unhook();
                Hook(session);
            }

            _worker.EngineSaving = EngineSaving(session);

            for (var i = 0; i < MaxInboxPerFrame; i++)
            {
                KeyValuePair<ulong, string> message;
                lock (_inboxGate)
                {
                    if (_inbox.Count == 0)
                    {
                        break;
                    }

                    message = _inbox.Dequeue();
                }

                if (message.Key != 0)
                {
                    _chatGate.Done(message.Key);
                }

                Guard("accept", delegate { Accept(message.Key, message.Value); });
            }

            for (var i = 0; i < MaxVerdictsPerFrame; i++)
            {
                CommandVerdict verdict;
                if (!_worker.TryTakeVerdict(out verdict))
                {
                    break;
                }

                var taken = verdict;
                Guard("execute", delegate { Execute(taken); });
            }

            Reply reply;
            while (_worker.TryTakeReply(out reply))
            {
                var taken = reply;
                Guard("reply", delegate { Send(taken.SteamId, taken.RequestId, taken.Text); });
            }

            while (true)
            {
                ulong joined;
                lock (_inboxGate)
                {
                    if (_joins.Count == 0)
                    {
                        break;
                    }

                    joined = _joins.Dequeue();
                }

                if (_worker.IsBanned(joined) && _multiplayer != null)
                {
                    _multiplayer.KickClient(joined, true, true);
                    _worker.Report("ban-enforced", "subject", joined.ToString(CultureInfo.InvariantCulture));
                    continue;
                }

                QueueJoinMotd(joined);
                _worker.WelcomeJoined(joined);
            }

            Guard("slice-b", delegate { SliceBTick(); });
            Guard("sdk", delegate { SdkTick(); });
            Guard("invoke", delegate { InvokeTick(); });
            Guard("chat", delegate { ChatTick(); });
            Guard("presence", delegate { PresenceTick(); });
            Guard("respawn", delegate { RespawnTick(); });
            Guard("kits", delegate { KitTick(); });
            Guard("welcome", delegate { WelcomeTick(); });
            Guard("pve", delegate { PveTick(); });
        }

        private void Guard(string step, Action action)
        {
            try
            {
                action();
            }
            catch (Exception error)
            {
                _worker.Report("step-error", "step", step, "type", error.GetType().Name, "message", CommandWorker.Truncate(error.Message, 300),
                    "where", CommandWorker.Truncate(error.StackTrace ?? string.Empty, 600));
            }
        }

        private void Hook(MySession session)
        {
            _hookedSession = session;
            _commandSystem = session.ChatSystem != null ? session.ChatSystem.CommandSystem : null;
            if (_commandSystem != null)
            {
                _commandSystem.OnUnhandledCommand += OnUnhandledCommand;
            }

            _multiplayer = MyMultiplayer.Static;
            if (_multiplayer != null)
            {
                _multiplayer.ClientJoined += OnClientJoined;
                _multiplayer.ClientLeft += OnClientLeft;
            }

            var chatPatch = InstallPlayerChatPatch();
            HookPve(session);
            if (!_sessionReported)
            {
                _sessionReported = true;
                _worker.Report("session-ready",
                    "consoleHook", _commandSystem != null ? "installed" : "missing",
                    "playerChat", chatPatch,
                    "joinHook", _multiplayer != null ? "installed" : "missing",
                    "world", session.CurrentPath ?? string.Empty);

                // L5-16 (L9-05): an OFFLINE-mode world (Sandbox.sbc OnlineMode, even when the
                // server cfg says otherwise) makes Keen rank every player Owner, which every
                // promote-level check in Keen and in mods then trusts. Heimdall's own ranks come
                // from the Controller, but say it loudly, here and in the app.
                if (session.OnlineMode == VRage.Game.MyOnlineModeEnum.OFFLINE)
                {
                    MyLog.Default.WriteLineAndConsole("[Heimdall.Commands] WARNING: this world runs in OFFLINE mode " +
                        "(OnlineMode in its Sandbox.sbc). Keen treats EVERY player as an Owner-level admin, so Keen's and " +
                        "mods' admin checks pass for anyone. Set OnlineMode to PUBLIC, PRIVATE or FRIENDS.");
                    _worker.WarnController(CommandWorker.WorldOfflineMode, "onlineMode=OFFLINE world=" + (session.CurrentPath ?? string.Empty));
                }
            }
        }

        private void Unhook()
        {
            if (_commandSystem != null)
            {
                _commandSystem.OnUnhandledCommand -= OnUnhandledCommand;
                _commandSystem = null;
            }

            if (_multiplayer != null)
            {
                _multiplayer.ClientJoined -= OnClientJoined;
                _multiplayer.ClientLeft -= OnClientLeft;
                _multiplayer = null;
            }

            UnhookPve(_hookedSession);
            _hookedSession = null;
        }

        /// <summary>
        /// Patch player chat only on the engine build it was written for: a
        /// prefix on the wrong build could swallow chat. Returns the state for the report.
        /// </summary>
        private string InstallPlayerChatPatch()
        {
            if (_harmony != null)
            {
                return "installed";
            }

            var expected = Environment.GetEnvironmentVariable(EngineVariable);
            var engine = EngineFingerprint();
            if (string.IsNullOrEmpty(expected) || !string.Equals(expected, engine, StringComparison.OrdinalIgnoreCase))
            {
                _worker.Report("player-chat-patch", "state", "refused", "reason", "engine-fingerprint", "engine", engine);
                return "refused:engine-fingerprint";
            }

            try
            {
                var chat = PlayerChatPatch.Install(HarmonyId, out _harmony);
                if (chat == "installed")
                {
                    // Slice H: shared faction respawn, on the same engine build gate.
                    try
                    {
                        _respawnPatch = RespawnPatch.Install(_harmony);
                    }
                    catch (Exception error)
                    {
                        _respawnPatch = "failed:" + error.GetType().Name;
                    }

                    _worker.Report("respawn-patch", "state", _respawnPatch);

                    // L5-10: the PvE turret target filter, on the same gate.
                    try
                    {
                        _pvePatch = PvePatch.Install(_harmony);
                    }
                    catch (Exception error)
                    {
                        _pvePatch = "failed:" + error.GetType().Name;
                    }

                    _worker.Report("pve-patch", "state", _pvePatch);

                    // L5-15b (L9-03 #2): PvE refuses building onto another player's grid.
                    try
                    {
                        _pveBuildPatch = PvePatch.InstallBuild(_harmony);
                    }
                    catch (Exception error)
                    {
                        _pveBuildPatch = "failed:" + error.GetType().Name;
                    }

                    _worker.Report("pve-build-patch", "state", _pveBuildPatch);
                }

                return chat;
            }
            catch (Exception error)
            {
                _worker.Report("player-chat-patch", "state", "failed", "type", error.GetType().Name);
                return "failed:" + error.GetType().Name;
            }
        }

        private static string EngineFingerprint()
        {
            try
            {
                using (var sha = SHA256.Create())
                using (var stream = File.OpenRead(typeof(MySession).Assembly.Location))
                {
                    var hash = sha.ComputeHash(stream);
                    var text = new StringBuilder(64);
                    foreach (var b in hash)
                    {
                        text.Append(b.ToString("x2", CultureInfo.InvariantCulture));
                    }

                    return text.ToString();
                }
            }
            catch (Exception)
            {
                return string.Empty;
            }
        }

        private static bool EngineSaving(MySession session)
        {
            if (MyAsyncSaving.InProgress)
            {
                return true;
            }

            // Unobservable counts as saving: a save is never confirmed blind.
            if (SnapshotFlag == null)
            {
                return true;
            }

            var value = SnapshotFlag.GetValue(session);
            return !(value is bool) || (bool)value;
        }

        /// <summary>Keen Remote API chat (game thread, inside MySandboxGame.Invoke).</summary>
        private void OnUnhandledCommand(string command, string body, List<IMyChatCommand> executable)
        {
            if (executable == null || !CommandParser.IsCommand(command))
            {
                return;
            }

            string raw;
            if (string.IsNullOrEmpty(body))
            {
                raw = command;
            }
            else if (body.StartsWith(command, StringComparison.Ordinal))
            {
                raw = body;
            }
            else
            {
                raw = command + " " + body;
            }

            if (!_consoleShapeReported)
            {
                _consoleShapeReported = true;
                _worker.Report("console-chat-shape", "command", command, "body", body ?? string.Empty, "raw", raw);
            }

            executable.Add(new ConsoleCommand(this, command, raw));
        }

        /// <summary>L9-01: a chat message whose author is not its network sender was dropped.</summary>
        internal void ReportForgedAuthor(ulong sender, ulong author)
        {
            _worker.Report("chat-author-forged", "sender", sender.ToString(CultureInfo.InvariantCulture), "author", author.ToString(CultureInfo.InvariantCulture));
        }

        /// <summary>Called from the player-chat prefix. False hides the message from global chat.</summary>
        internal bool OnPlayerChat(ulong author, string text, byte channel)
        {
            if (!CommandParser.IsCommand(text))
            {
                return OnPlayerText(author, text, channel);
            }

            // Live finding (L5-01): Keen's Remote API chat is handled by the
            // command system AND then sent as chat from the server's own
            // identity, which arrives here. The console path already ran it:
            // hide the echo, never run it twice.
            if (author == Sync.MyId)
            {
                if (!_echoReported)
                {
                    _echoReported = true;
                    _worker.Report("server-echo-hidden", "author", author.ToString(CultureInfo.InvariantCulture));
                }

                return false;
            }

            Enqueue(author, text);
            return false;
        }

        internal void Enqueue(ulong steamId, string text)
        {
            string refused = null;
            lock (_inboxGate)
            {
                // L5-15 (L9-01 #10): one author can't fill the shared inbox. The console isn't gated.
                refused = steamId != 0 ? _chatGate.Admit(steamId, NowMs()) : null;
                if (refused == null)
                {
                    if (_inbox.Count < MaxInbox)
                    {
                        _inbox.Enqueue(new KeyValuePair<ulong, string>(steamId, text));
                        return;
                    }

                    if (steamId != 0)
                    {
                        _chatGate.Done(steamId);
                    }
                }
            }

            if (refused == null)
            {
                _worker.Report("inbox-full", "actor", steamId.ToString(CultureInfo.InvariantCulture));
                return;
            }

            int dropped;
            if (_chatGate.TakeNotice(steamId, NowMs(), out dropped))
            {
                _worker.Report("chat-rate-limited", "actor", steamId.ToString(CultureInfo.InvariantCulture), "why", refused,
                    "dropped", dropped.ToString(CultureInfo.InvariantCulture));
                _worker.QueueReply(steamId, null, "Too many commands at once; wait a moment and try again.");
            }
        }

        private void OnClientJoined(ulong steamId, string name)
        {
            _worker.Report("client-joined", "steamId", steamId.ToString(CultureInfo.InvariantCulture));
            _sdk.Publish("player.joined", "steamId", steamId.ToString(CultureInfo.InvariantCulture), "name", name ?? string.Empty);
            NotePresenceJoin(steamId, null);
            lock (_inboxGate)
            {
                if (_joins.Count < MaxInbox)
                {
                    _joins.Enqueue(steamId);
                }
            }
        }

        // ---- accept: parse, cooldown, resolve, submit ------------------------

        private void Accept(ulong steamId, string text, InvokeRequest sink = null)
        {
            var actor = steamId == 0 ? "console" : steamId.ToString(CultureInfo.InvariantCulture);
            ParsedCommand command;
            string error;
            if (!CommandParser.TryParse(text, ExtensionSpec, out command, out error))
            {
                _worker.Report("command-parse-refused", "actor", actor, "reason", error);
                Refuse(steamId, sink, "refused", error, 0);
                return;
            }

            if (sink != null && command.Name != sink.Command)
            {
                // L5-09: an invoked name must parse back to itself, never to another command.
                _worker.Report("command-parse-refused", "actor", actor, "reason", "invoke-name-mismatch", "command", sink.Command);
                Refuse(steamId, sink, "refused", "That command can't be run this way.", 0);
                return;
            }

            var spec = SpecFor(command.Name);
            // L5-15 (L9-01 #15): checked and started together, so quick repeats are refused
            // while the first is still with the Controller. Given back if it doesn't run.
            long cooldownUntil;
            var wait = _cooldowns.TryStart(actor, spec, NowMs(), out cooldownUntil);
            if (wait > 0)
            {
                _worker.Report("command-cooldown", "actor", actor, "command", command.Name, "seconds", wait.ToString(CultureInfo.InvariantCulture));
                Refuse(steamId, sink, "cooldown", "!" + ParsedCommand.ChatName(command.Name) + " is on cooldown for " + wait + " s.", wait);
                return;
            }

            var job = new CommandJob
            {
                RequestId = CommandWorker.NewRequestId(),
                Actor = actor,
                ActorSteamId = steamId,
                Command = command,
                Arguments = command.Args,
                Origin = sink != null ? sink.Origin : null,
                CooldownUntil = cooldownUntil
            };
            if (!Resolve(job, out error))
            {
                _cooldowns.Release(actor, spec, cooldownUntil);
                _worker.Report("command-resolve-refused", "actor", actor, "command", command.Name, "reason", error);
                Refuse(steamId, sink, "refused", error, 0);
                return;
            }

            if (command.Name.StartsWith("ext.", StringComparison.Ordinal))
            {
                // L5-20 (L9-14 #6): a plugin command that names a player is target-protected on
                // every path (chat, the section 16 invoke slot, the staff slot). The target comes
                // from the command's own declared form, never from what the caller sends.
                string subject;
                if (!StaffForms.ExtensionTarget(StaffForms.ExtensionForm(_sdk.Find(command.Name)), command.Args, OnlineSteamId, out subject, out error))
                {
                    _cooldowns.Release(actor, spec, cooldownUntil);
                    _worker.Report("command-resolve-refused", "actor", actor, "command", command.Name, "reason", "target-unresolved");
                    Refuse(steamId, sink, "refused", error, 0);
                    return;
                }

                job.TargetSubject = subject ?? (sink != null ? sink.TargetSubject : null);
            }

            _worker.Report("command-received", "requestId", job.RequestId, "actor", actor, "command", command.Name,
                "origin", steamId == 0 ? "console" : "player", "target", job.TargetSubject ?? job.Target ?? string.Empty);
            _invokes.Hold(job.RequestId, sink);
            if (!_worker.TrySubmit(job))
            {
                _cooldowns.Release(actor, spec, cooldownUntil);
                _invokes.Mark(job.RequestId, "busy", "queue-full", null);
                Send(steamId, job.RequestId, "The server is busy; try again.");
            }
        }

        private static long NowMs()
        {
            return DateTime.UtcNow.Ticks / TimeSpan.TicksPerMillisecond;
        }

        /// <summary>Names to Steam IDs, on the game thread, before the authority check.</summary>
        private bool Resolve(CommandJob job, out string error)
        {
            error = null;
            var args = job.Command.Args;
            MyPlayer player;
            switch (job.Command.Name)
            {
                case "kick":
                    if (!FindOnline(args[0], out player, out error))
                    {
                        return false;
                    }

                    job.Target = player.DisplayName;
                    job.TargetSubject = player.Id.SteamId.ToString(CultureInfo.InvariantCulture);
                    return true;
                case "ban":
                    if (CommandParser.IsSteamId(args[0]))
                    {
                        job.TargetSubject = args[0];
                        job.Target = args[0];
                        return true;
                    }

                    if (!FindOnline(args[0], out player, out error))
                    {
                        return false;
                    }

                    job.Target = player.DisplayName;
                    job.TargetSubject = player.Id.SteamId.ToString(CultureInfo.InvariantCulture);
                    return true;
                case "unban":
                    if (!CommandParser.IsSteamId(args[0]))
                    {
                        error = "Usage: !unban <steamId>";
                        return false;
                    }

                    job.Target = args[0];
                    job.TargetSubject = args[0];
                    return true;
                case "mute":
                case "unmute":
                    // A Steam ID works for a player on another server or offline.
                    if (CommandParser.IsSteamId(args[0]))
                    {
                        job.Target = args[0];
                        job.TargetSubject = args[0];
                        return true;
                    }

                    if (!FindOnline(args[0], out player, out error))
                    {
                        return false;
                    }

                    job.Target = player.DisplayName;
                    job.TargetSubject = player.Id.SteamId.ToString(CultureInfo.InvariantCulture);
                    return true;
                case "tp":
                    double x, y, z;
                    if (CommandParser.TryCoordinates(args, out x, out y, out z))
                    {
                        job.Target = string.Format(CultureInfo.InvariantCulture, "{0},{1},{2}", x, y, z);
                        return true;
                    }

                    if (args.Length > 2 || (args.Length == 2 && !string.Equals(args[1], "here", StringComparison.OrdinalIgnoreCase)))
                    {
                        error = "Usage: !tp <player> | !tp <player> here | !tp <x> <y> <z>";
                        return false;
                    }

                    if (!FindOnline(args[0], out player, out error))
                    {
                        return false;
                    }

                    job.Target = player.DisplayName;
                    job.TargetSubject = player.Id.SteamId.ToString(CultureInfo.InvariantCulture);
                    return true;
                case "grids.list":
                case "grids.stop":
                case "grids.delete":
                case "backup.list":
                case "backup.restore":
                    job.Target = args.Length > 0 ? args[0] : null;
                    return true;
                case "promote":
                case "demote":
                    if (CommandParser.IsSteamId(args[0]))
                    {
                        job.Target = args[0];
                        job.TargetSubject = args[0];
                        return true;
                    }

                    if (!FindOnline(args[0], out player, out error))
                    {
                        return false;
                    }

                    job.Target = player.DisplayName;
                    job.TargetSubject = player.Id.SteamId.ToString(CultureInfo.InvariantCulture);
                    return true;
                case "give":
                    if (!FindOnline(args[0], out player, out error))
                    {
                        return false;
                    }

                    job.Target = player.DisplayName;
                    job.TargetSubject = player.Id.SteamId.ToString(CultureInfo.InvariantCulture);
                    return true;
                case "vote":
                    var kind = args[0].ToLowerInvariant();
                    if (kind != "restart" && kind != "day" && kind != "yes" && kind != "no")
                    {
                        error = "Usage: !vote restart | !vote day | !vote yes | !vote no";
                        return false;
                    }

                    job.Target = kind;
                    return true;
                default:
                    return true;
            }
        }

        /// <summary>An online player's Steam ID by name or Steam ID, or null (none, or more than one).</summary>
        private static string OnlineSteamId(string key)
        {
            MyPlayer player;
            string ignored;
            return FindOnline(key, out player, out ignored) ? player.Id.SteamId.ToString(CultureInfo.InvariantCulture) : null;
        }

        private static bool FindOnline(string key, out MyPlayer found, out string error)
        {
            found = null;
            error = null;
            var matches = 0;
            foreach (var player in MySession.Static.Players.GetOnlinePlayers())
            {
                var steam = player.Id.SteamId.ToString(CultureInfo.InvariantCulture);
                if (steam == key || string.Equals(player.DisplayName, key, StringComparison.OrdinalIgnoreCase))
                {
                    found = player;
                    matches++;
                }
            }

            if (matches == 1)
            {
                return true;
            }

            found = null;
            error = matches == 0 ? "No online player matches '" + key + "'." : "More than one player matches '" + key + "'; use the Steam ID.";
            return false;
        }

        // ---- execute (game thread, after the Controller allowed it) --------------

        private void Execute(CommandVerdict verdict)
        {
            var job = verdict.Job;
            if (verdict.Unavailable)
            {
                _cooldowns.Release(job.Actor, SpecFor(job.Command.Name), job.CooldownUntil);
                _invokes.Mark(job.RequestId, "unavailable", verdict.Error, verdict.Rank);
                Send(job.ActorSteamId, job.RequestId, "Not run: the Heimdall Controller did not authorize it (" + verdict.Error + ").");
                return;
            }

            if (!verdict.Allowed)
            {
                _cooldowns.Release(job.Actor, SpecFor(job.Command.Name), job.CooldownUntil);
                _invokes.Mark(job.RequestId, "denied", verdict.Reason, verdict.Rank);
                Send(job.ActorSteamId, job.RequestId, "Denied: !" + ParsedCommand.ChatName(job.Command.Name) + " (" + verdict.Reason + ", rank " + verdict.Rank + ").");
                return;
            }

            _invokes.Mark(job.RequestId, "failed", string.Empty, verdict.Rank);
            string detail;
            string text;
            bool ok;
            switch (job.Command.Name)
            {
                case "help":
                    ok = Help(verdict, _sdk, out text);
                    detail = "listed";
                    break;
                case "motd":
                    text = verdict.Motd.Length > 0 ? verdict.Motd : "No message of the day is set.";
                    ok = true;
                    detail = "shown";
                    break;
                case "players":
                    ok = Players(out text);
                    detail = "listed";
                    break;
                case "kick":
                    ok = Kick(job, out text, out detail);
                    break;
                case "ban":
                case "unban":
                    // The worker already reported the outcome that committed it.
                    BanOrUnban(verdict, out text);
                    _invokes.MarkCommitted(job.RequestId, verdict.Committed);
                    Send(job.ActorSteamId, job.RequestId, text);
                    return;
                case "mute":
                case "unmute":
                    // As for bans: the worker reported the outcome that committed it.
                    MuteOrUnmute(verdict, out text);
                    _invokes.MarkCommitted(job.RequestId, verdict.Committed);
                    Send(job.ActorSteamId, job.RequestId, text);
                    return;
                case "tp":
                    ok = Teleport(job, out text, out detail);
                    break;
                case "grids.list":
                    ok = ListGrids(job, out text, out detail);
                    break;
                case "grids.stop":
                    ok = StopGrid(job, out text, out detail);
                    break;
                case "say":
                    var message = job.Command.Rest(0);
                    if (message.TrimStart().StartsWith("!", StringComparison.Ordinal))
                    {
                        // A server message starting with '!' is the Remote API echo the
                        // prefix hides; it would never reach anyone.
                        ok = false;
                        detail = "leading-bang";
                        text = "Server messages cannot start with '!'.";
                        break;
                    }

                    Broadcast(message, "Server");
                    ok = true;
                    detail = "broadcast";
                    text = "Broadcast sent.";
                    break;
                case "save":
                    if (StartSave(job, out text, out detail))
                    {
                        // The worker reports the outcome once the save is on disk. The run's
                        // answer is now: ok, reason "started" (not yet confirmed on disk).
                        _invokes.MarkStarted(job.RequestId, true, detail);
                        Send(job.ActorSteamId, job.RequestId, text);
                        return;
                    }

                    ok = false;
                    break;
                case "promote":
                case "demote":
                    text = verdict.Committed
                        ? (job.Command.Name == "promote" ? "Promoted " : "Demoted ") + job.Target + " to " + verdict.NewRank + "."
                        : "The Controller did not confirm the rank change; nothing changed.";
                    _invokes.MarkCommitted(job.RequestId, verdict.Committed);
                    Send(job.ActorSteamId, job.RequestId, text);
                    return;
                case "give":
                    ok = Give(job, out text, out detail);
                    break;
                case "kits.list":
                    ok = KitsList(job, out text, out detail);
                    break;
                case "kits.claim":
                    // Finished when the Controller's reserve comes back (CommandsPlugin.Kits.cs).
                    KitClaimStart(verdict);
                    return;
                case "vote":
                    ok = Vote(job, out text, out detail);
                    break;
                case "vote.day":
                    ok = VoteDay(out text, out detail);
                    Announce(text);
                    break;
                case "vote.restart":
                case "grids.delete":
                case "backup.list":
                case "backup.restore":
                    // Finished later (save evidence, archiver or handler callback).
                    Deferred(verdict);
                    return;
                default:
                    if (job.Command.Name.StartsWith("ext.", StringComparison.Ordinal))
                    {
                        // An SDK command: the plugin's handler, after the rank check and audit.
                        Deferred(verdict);
                        return;
                    }

                    ok = false;
                    detail = "not-implemented";
                    text = "Not implemented.";
                    break;
            }

            _worker.ReportOutcome(job, ok, detail);
            // An invoked built-in (motd, kits.list) answers with its real status, not the "failed" placeholder.
            _invokes.Mark(job.RequestId, ok ? "ok" : "failed", ok ? string.Empty : (detail ?? "failed"), null);
            Send(job.ActorSteamId, job.RequestId, text);
        }

        private static bool Help(CommandVerdict verdict, SdkHost sdk, out string text)
        {
            var args = verdict.Job.Command.Args;
            if (args.Length >= 1)
            {
                // One or two words: !help grids list, !help sample hello.
                var name = string.Join(".", args).TrimStart('!').ToLowerInvariant().Replace(' ', '.');
                var spec = CommandCatalog.Find(name);
                var extension = spec == null ? sdk.Find("ext." + name) : null;
                if (extension != null)
                {
                    text = "Usage: " + extension.Spec.Usage + "\n" + extension.Spec.Summary + "\nPlugin command (" + extension.Plugin +
                           "), default rank " + extension.Level + "; the server decides when you run it.";
                    return true;
                }

                if (spec == null)
                {
                    text = "Unknown command " + string.Join(" ", args) + ". Try !help.";
                    return true;
                }

                var allowed = Array.IndexOf(verdict.Commands, spec.Name) >= 0;
                text = "Usage: " + spec.Usage + "\n" + spec.Summary +
                       (allowed ? "\nYour rank (" + verdict.Rank + ") may use it." : "\nYour rank (" + verdict.Rank + ") may not use it.");
                return true;
            }

            var lines = new StringBuilder("Commands for rank " + verdict.Rank + ":");
            foreach (var name in verdict.Commands)
            {
                var spec = CommandCatalog.Find(name);
                if (spec != null)
                {
                    lines.Append('\n').Append(spec.Usage);
                }
            }

            var plugins = new List<string>();
            foreach (var extension in sdk.Commands)
            {
                plugins.Add(extension.Spec.Usage + "  (" + extension.Level + ")");
            }

            if (plugins.Count > 0)
            {
                plugins.Sort(StringComparer.Ordinal);
                lines.Append("\nPlugin commands:");
                foreach (var line in plugins)
                {
                    lines.Append("\n").Append(line);
                }
            }

            text = lines.ToString();
            return true;
        }

        private static bool Players(out string text)
        {
            var online = MySession.Static.Players.GetOnlinePlayers();
            var lines = new StringBuilder(online.Count + " online");
            var shown = 0;
            foreach (var player in online)
            {
                if (shown++ >= 40)
                {
                    lines.Append("\n...");
                    break;
                }

                lines.Append('\n').Append(player.DisplayName).Append(" (").Append(player.Id.SteamId).Append(')');
            }

            text = lines.ToString();
            return true;
        }

        private bool Kick(CommandJob job, out string text, out string detail)
        {
            ulong steam;
            if (_multiplayer == null || !ulong.TryParse(job.TargetSubject, NumberStyles.None, CultureInfo.InvariantCulture, out steam))
            {
                text = "Kick failed.";
                detail = "no-multiplayer";
                return false;
            }

            _multiplayer.KickClient(steam, true, true);
            text = "Kicked " + job.Target + ".";
            detail = "kicked";
            return true;
        }

        private void BanOrUnban(CommandVerdict verdict, out string text)
        {
            var job = verdict.Job;
            if (!verdict.Committed)
            {
                text = "The Controller did not confirm the " + job.Command.Name + "; nothing changed here.";
                return;
            }

            if (job.Command.Name == "unban")
            {
                text = "Unbanned " + job.TargetSubject + ".";
                return;
            }

            ulong steam;
            MyPlayer online;
            if (_multiplayer != null &&
                ulong.TryParse(job.TargetSubject, NumberStyles.None, CultureInfo.InvariantCulture, out steam) &&
                MySession.Static.Players.TryGetPlayerBySteamId(steam, out online))
            {
                _multiplayer.KickClient(steam, true, true);
                text = "Banned and disconnected " + job.Target + ".";
            }
            else
            {
                text = "Banned " + job.Target + ".";
            }

            _worker.Report("ban-applied", "requestId", job.RequestId, "subject", job.TargetSubject);
        }

        private static MyCharacter CharacterOf(ulong steamId)
        {
            MyPlayer player;
            return steamId != 0 && MySession.Static.Players.TryGetPlayerBySteamId(steamId, out player) ? player.Character : null;
        }

        private static bool Teleport(CommandJob job, out string text, out string detail)
        {
            var args = job.Command.Args;
            var self = CharacterOf(job.ActorSteamId);
            double x, y, z;
            if (CommandParser.TryCoordinates(args, out x, out y, out z))
            {
                return Move(self, new Vector3D(x, y, z), "coordinates", out text, out detail);
            }

            ulong steam;
            ulong.TryParse(job.TargetSubject, NumberStyles.None, CultureInfo.InvariantCulture, out steam);
            var other = CharacterOf(steam);
            if (other == null)
            {
                text = job.Target + " has no character to teleport.";
                detail = "target-has-no-character";
                return false;
            }

            if (args.Length == 2)
            {
                if (self == null)
                {
                    text = "You have no character to teleport to.";
                    detail = "actor-has-no-character";
                    return false;
                }

                return Move(other, Beside(self), "player-to-actor", out text, out detail);
            }

            return Move(self, Beside(other), "actor-to-player", out text, out detail);
        }

        private static Vector3D Beside(MyCharacter character)
        {
            var matrix = character.WorldMatrix;
            return matrix.Translation + matrix.Backward * 2.0;
        }

        private static bool Move(MyCharacter character, Vector3D position, string kind, out string text, out string detail)
        {
            if (character == null)
            {
                text = "There is no character to teleport (the console has none).";
                detail = "actor-has-no-character";
                return false;
            }

            if (character.Parent != null)
            {
                text = "Leave the seat first.";
                detail = "in-seat";
                return false;
            }

            // L5-23 (CONCEALMENT.md 5.2): an instant arrival. Reveal concealed groups near the
            // destination first, so the character never lands inside a bodiless grid. Skipped
            // while revealDistance is still 0 (nothing conceals that early after a start).
            var conceal = ConcealSlot.Current();
            if (conceal != null)
            {
                conceal.RevealNear(position.X, position.Y, position.Z, "commands-tp");
            }

            ((IMyEntity)character).SetPosition(position);
            text = string.Format(CultureInfo.InvariantCulture, "Teleported ({0}) to {1:0.0}, {2:0.0}, {3:0.0}.", kind, position.X, position.Y, position.Z);
            detail = kind;
            return true;
        }

        private static bool ListGrids(CommandJob job, out string text, out string detail)
        {
            long owner = 0;
            if (job.Target != null)
            {
                MyPlayer player;
                string error;
                ulong steam;
                if (ulong.TryParse(job.Target, NumberStyles.None, CultureInfo.InvariantCulture, out steam))
                {
                    owner = MySession.Static.Players.TryGetIdentityId(steam);
                }
                else if (FindOnline(job.Target, out player, out error))
                {
                    owner = player.Identity.IdentityId;
                }

                if (owner == 0)
                {
                    text = "No player matches '" + job.Target + "'.";
                    detail = "unknown-owner";
                    return false;
                }
            }

            var lines = new StringBuilder();
            var total = 0;
            var concealed = 0;
            var conceal = ConcealSlot.Current();
            foreach (var entity in MyEntities.GetEntities())
            {
                var grid = entity as MyCubeGrid;
                if (grid == null || grid.Closed || grid.Physics == null)
                {
                    continue;
                }

                if (owner != 0 && !grid.BigOwners.Contains(owner))
                {
                    continue;
                }

                total++;
                // L5-23: a cheap read (isConcealed); listing never reveals.
                var hidden = conceal != null && conceal.IsConcealed(grid.EntityId);
                if (hidden)
                {
                    concealed++;
                }

                if (total <= 20)
                {
                    lines.Append('\n').Append(grid.DisplayName).Append(" [").Append(grid.EntityId).Append("] blocks=").Append(grid.BlocksCount);
                    if (hidden)
                    {
                        lines.Append(" concealed");
                    }
                }
            }

            text = total + " grid(s)" + (concealed > 0 ? ", " + concealed + " concealed" : string.Empty) +
                   (total > 20 ? " (first 20)" : string.Empty) + lines;
            detail = "listed=" + total + (conceal != null ? ";concealed=" + concealed : string.Empty);
            return true;
        }

        private static bool StopGrid(CommandJob job, out string text, out string detail)
        {
            MyCubeGrid grid = null;
            long id;
            MyEntity entity;
            if (long.TryParse(job.Target, NumberStyles.AllowLeadingSign, CultureInfo.InvariantCulture, out id) &&
                MyEntities.TryGetEntityById(id, out entity))
            {
                grid = entity as MyCubeGrid;
            }

            if (grid == null)
            {
                var matches = 0;
                foreach (var candidate in MyEntities.GetEntities())
                {
                    var named = candidate as MyCubeGrid;
                    if (named != null && !named.Closed && string.Equals(named.DisplayName, job.Target, StringComparison.OrdinalIgnoreCase))
                    {
                        grid = named;
                        matches++;
                    }
                }

                if (matches > 1)
                {
                    text = "More than one grid is named '" + job.Target + "'; use the entity ID.";
                    detail = "ambiguous";
                    return false;
                }
            }

            if (grid == null || grid.Closed)
            {
                text = "No grid matches '" + job.Target + "'.";
                detail = "unknown-grid";
                return false;
            }

            // L5-23 (CONCEALMENT.md 5.2): a concealed group is already at rest. Answer
            // without revealing it; stopping it would need a reveal for nothing.
            var conceal = ConcealSlot.Current();
            if (conceal != null && conceal.IsConcealed(grid.EntityId))
            {
                text = grid.DisplayName + " is already stopped (concealed).";
                detail = "already-stopped-concealed;grid=" + grid.EntityId.ToString(CultureInfo.InvariantCulture);
                return true;
            }

            var group = new List<IMyCubeGrid>();
            MyAPIGateway.GridGroups.GetGroup(grid, GridLinkTypeEnum.Physical, group);
            var stopped = 0;
            foreach (var member in group)
            {
                if (member.Physics != null)
                {
                    member.Physics.LinearVelocity = Vector3.Zero;
                    member.Physics.AngularVelocity = Vector3.Zero;
                    stopped++;
                }
            }

            text = "Stopped " + grid.DisplayName + " (" + stopped + " grid(s)).";
            detail = "stopped=" + stopped + ";grid=" + grid.EntityId.ToString(CultureInfo.InvariantCulture);
            return true;
        }

        private bool StartSave(CommandJob job, out string text, out string detail)
        {
            return StartSave(job, null, out text, out detail);
        }

        /// <summary>
        /// Start an async save and hand the worker a watch. With a template the
        /// caller chooses the entities and whether they must be present or absent.
        /// </summary>
        private bool StartSave(CommandJob job, SaveWatch template, out string text, out string detail)
        {
            var session = MySession.Static;
            if (MyAsyncSaving.InProgress)
            {
                text = "A save is already in progress.";
                detail = "save-in-progress";
                return false;
            }

            var watch = template;
            if (watch == null)
            {
                // SaveEvidence proves durability through one entity it expects in the
                // rewritten world file: any saved grid that exists now.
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
                    text = "Nothing in the world can prove the save reached disk; not saved.";
                    detail = "no-sentinel-entity";
                    return false;
                }

                watch = new SaveWatch { SentinelEntity = sentinel };
            }

            var began = DateTime.UtcNow;
            MyAsyncSaving.Start(null, null);
            watch.Job = job;
            watch.WorldDirectory = session.CurrentPath;
            watch.BeganUtc = began;
            watch.DeadlineUtc = began.AddSeconds(SaveTimeoutSeconds);
            _worker.WatchSave(watch);
            _worker.Report("save-started", "requestId", job.RequestId, "world", session.CurrentPath ?? string.Empty,
                "sentinel", string.Join(",", Array.ConvertAll(watch.Entities, id => id.ToString(CultureInfo.InvariantCulture))),
                "expect", watch.ExpectAbsent ? "absent" : "present");
            text = "Saving; you will be told when it is on disk.";
            detail = "started";
            return true;
        }

        // ---- replies ---------------------------------------------------------------

        /// <summary>Private reply. The console has no chat target: its replies go to the report and the log.</summary>
        private void Send(ulong steamId, string requestId, string text)
        {
            _worker.Report("command-reply", "requestId", requestId ?? string.Empty,
                "to", steamId == 0 ? "console" : steamId.ToString(CultureInfo.InvariantCulture), "text", text);
            if (_invokes.Deliver(requestId, text))
            {
                return;
            }

            if (steamId == 0)
            {
                MyLog.Default.WriteLineAndConsole("[Heimdall.Commands] " + text);
                return;
            }

            var server = MyMultiplayer.Static as MyDedicatedServerBase;
            if (server != null)
            {
                server.SendChatMessageToPlayer(text, steamId);
            }
        }

        /// <summary>
        /// Global server chat on the same path Keen's Remote API uses
        /// (MyMultiplayerBase.SendChatMessage with a custom author), so it reaches
        /// every client and Keen's own chat history.
        /// </summary>
        internal static void Broadcast(string text, string author)
        {
            var multiplayer = MyMultiplayer.Static;
            if (multiplayer != null)
            {
                multiplayer.SendChatMessage(text, ChatChannel.Global, 0, new VRage.GameServices.ChatMessageCustomData(author));
            }
        }

        /// <summary>The Remote API path: one instance per message, run by MyChatCommandSystem.Handle.</summary>
        private sealed class ConsoleCommand : IMyChatCommand
        {
            private readonly CommandsPlugin _plugin;
            private readonly string _raw;

            public ConsoleCommand(CommandsPlugin plugin, string command, string raw)
            {
                _plugin = plugin;
                _raw = raw;
                CommandText = command;
            }

            public string CommandText { get; private set; }

            public string HelpText
            {
                get { return "Heimdall command"; }
            }

            public string HelpSimpleText
            {
                get { return "Heimdall command"; }
            }

            public MyPromoteLevel VisibleTo
            {
                get { return MyPromoteLevel.None; }
            }

            public void Handle(string[] args)
            {
                _plugin.Enqueue(0, _raw);
            }
        }
    }
}
