using System;
using System.Collections.Generic;
using System.IO;
using System.Reflection;
using System.Text;
using System.Web.Script.Serialization;
using HarmonyLib;
using Sandbox.Engine.Multiplayer;
using Sandbox.Game;
using Sandbox.Game.World;
using Sandbox.ModAPI;
using VRage.Game;
using VRage.GameServices;
using VRage.Plugins;

namespace Heimdall.Native.Redirect
{
    /// <summary>
    /// Slice F0 (lab only): proves that a dedicated server can move a vanilla
    /// client to another server with nothing installed on the client.
    ///
    /// The vanilla client has no server-to-client "join that server" message.
    /// What it has is the ModAPI call <c>MyAPIGateway.Multiplayer.JoinServer</c>
    /// (client: unload to menu, ping the address, then the normal join path).
    /// A server reaches it the usual way: the server adds a
    /// workshop mod to the world it sends joining clients (the client downloads
    /// it like any world mod), and that mod's script calls JoinServer when the
    /// server sends it a message.
    ///
    /// Two client mods are supported (HEIMDALL_REDIRECT_FORMAT):
    /// - legacy (lab default, F0 only): an existing published redirect mod
    ///   (3270275515), its channel 4352 and its protobuf <c>JoinServerMessage</c>,
    ///   written by a hand-written encoder, for tests before the Heimdall mod is published.
    /// - heimdall (production): the Heimdall client mod (heimdall/client-mod),
    ///   channel <see cref="HeimdallClient.HeimdallMoveMessage.Channel"/>, its own
    ///   wire format. HEIMDALL_REDIRECT_MOD must name the owner's published ID;
    ///   without it nothing is injected or sent.
    ///
    /// Modes (HEIMDALL_REDIRECT_MODE):
    /// - send: inject the mod into served worlds; HEIMDALL_REDIRECT_AFTER seconds
    ///   after a player spawns, send them to HEIMDALL_REDIRECT_TO once.
    /// - observe: report who joins and spawns (the destination side).
    /// - inject (production, L1-15): inject the mod into served worlds and
    ///   send nothing. The host sets it on every server when the owner turns
    ///   player transfer on; the moves themselves come from the Controller
    ///   (the lobby's orders, sent by Heimdall.Native.Destination).
    /// </summary>
    public sealed class RedirectPlugin : IPlugin, IDisposable
    {
        public const ushort LegacyChannel = 4352;
        public const ulong LegacyModId = 3270275515UL;
        private const string Id = "heimdall.native.redirect";
        private const int FramesPerSecond = 60;

        private static RedirectPlugin _instance;
        private static readonly JavaScriptSerializer Json = new JavaScriptSerializer();

        private string _report;
        private string _mode = "observe";
        private string _target;
        private ulong _modId = LegacyModId;
        private string _format = "legacy";
        private string _formatError;
        private long _afterFrames = 15 * FramesPerSecond;
        private long _frame;
        private bool _hooked;
        private HarmonyLib.Harmony _harmony;
        private readonly Dictionary<ulong, long> _due = new Dictionary<ulong, long>();
        private readonly HashSet<ulong> _sent = new HashSet<ulong>();
        private readonly object _gate = new object();

        public void Init(object gameInstance)
        {
            _instance = this;
            _report = Environment.GetEnvironmentVariable("HEIMDALL_REDIRECT_REPORT");
            _mode = (Environment.GetEnvironmentVariable("HEIMDALL_REDIRECT_MODE") ?? "observe").Trim().ToLowerInvariant();
            _target = Environment.GetEnvironmentVariable("HEIMDALL_REDIRECT_TO");
            _format = (Environment.GetEnvironmentVariable("HEIMDALL_REDIRECT_FORMAT") ?? "legacy").Trim().ToLowerInvariant();
            ulong mod;
            var hasMod = ulong.TryParse(Environment.GetEnvironmentVariable("HEIMDALL_REDIRECT_MOD"), out mod) && mod != 0;
            if (hasMod)
            {
                _modId = mod;
            }

            if (_format != "legacy" && _format != "heimdall")
            {
                _formatError = "unknown-format";
            }
            else if (_format == "heimdall" && !hasMod)
            {
                // Never fall back to the legacy mod ID with Heimdall's wire format.
                _formatError = "heimdall-format-needs-mod-id";
            }
            else if (_target != null && !HeimdallClient.HeimdallMoveMessage.ValidAddress(_target))
            {
                _formatError = "invalid-target";
            }

            if (_formatError != null && (_mode == "send" || _mode == "inject"))
            {
                _mode = "observe";
            }

            long after;
            if (long.TryParse(Environment.GetEnvironmentVariable("HEIMDALL_REDIRECT_AFTER"), out after) && after >= 0)
            {
                _afterFrames = after * FramesPerSecond;
            }

            var patched = "none";
            if (_mode == "send" || _mode == "inject")
            {
                try
                {
                    _harmony = new HarmonyLib.Harmony(Id);
                    var getWorld = typeof(MySession).GetMethod(
                        "GetWorld",
                        BindingFlags.Instance | BindingFlags.Public,
                        null,
                        new[] { typeof(bool), typeof(bool) },
                        null);
                    if (getWorld == null)
                    {
                        patched = "missing:MySession.GetWorld(Boolean, Boolean)";
                    }
                    else
                    {
                        _harmony.Patch(getWorld, postfix: new HarmonyMethod(
                            typeof(RedirectPlugin).GetMethod("ServedWorld", BindingFlags.Static | BindingFlags.NonPublic)));
                        patched = "installed";
                    }
                }
                catch (Exception error)
                {
                    patched = "failed:" + error.GetType().Name + ":" + error.Message;
                }
            }

            Write("redirect-init", "mode", _mode, "target", _target ?? string.Empty, "mod", _modId.ToString(),
                "afterSeconds", (_afterFrames / FramesPerSecond).ToString(), "getWorldPatch", patched,
                "format", _format, "formatError", _formatError ?? string.Empty);
        }

        public void Update()
        {
            _frame++;
            try
            {
                if (!_hooked)
                {
                    Hook();
                    return;
                }

                if (_mode != "send" || string.IsNullOrEmpty(_target))
                {
                    return;
                }

                List<ulong> ready = null;
                foreach (var pair in _due)
                {
                    if (pair.Value <= _frame)
                    {
                        (ready ?? (ready = new List<ulong>())).Add(pair.Key);
                    }
                }

                if (ready == null)
                {
                    return;
                }

                foreach (var steam in ready)
                {
                    _due.Remove(steam);
                    _sent.Add(steam);
                    var heimdall = _format == "heimdall";
                    var bytes = heimdall ? HeimdallClient.HeimdallMoveMessage.Encode(_target, 0) : EncodeJoinServer(_target, 0);
                    var channel = heimdall ? HeimdallClient.HeimdallMoveMessage.Channel : LegacyChannel;
                    var ok = MyAPIGateway.Multiplayer.SendMessageTo(channel, bytes, steam, true);
                    Write("redirect-sent", "steamId", steam.ToString(), "to", _target, "bytes", bytes.Length.ToString(),
                        "accepted", ok ? "true" : "false");
                }
            }
            catch (Exception error)
            {
                Write("tick-error", "error", error.GetType().Name + ": " + error.Message);
            }
        }

        private void Hook()
        {
            var session = MySession.Static;
            if (session == null || !session.Ready || MyMultiplayer.Static == null)
            {
                return;
            }

            MyMultiplayer.Static.ClientJoined += OnClientJoined;
            MyMultiplayer.Static.ClientLeft += OnClientLeft;
            MyVisualScriptLogicProvider.PlayerSpawned += OnPlayerSpawned;
            _hooked = true;
            Write("session-ready", "mode", _mode, "frame", _frame.ToString());
        }

        private void OnClientJoined(ulong steam, string name)
        {
            Write("client-joined", "steamId", steam.ToString(), "name", name ?? string.Empty);
        }

        private void OnClientLeft(ulong steam, MyChatMemberStateChangeEnum state)
        {
            Write("client-left", "steamId", steam.ToString(), "state", state.ToString(),
                "afterRedirect", _sent.Contains(steam) ? "true" : "false");
        }

        private void OnPlayerSpawned(long identity)
        {
            var steam = MySession.Static == null ? 0UL : MySession.Static.Players.TryGetSteamId(identity);
            Write("player-spawned", "identity", identity.ToString(), "steamId", steam.ToString());
            if (_mode == "send" && steam != 0 && !_sent.Contains(steam) && !_due.ContainsKey(steam))
            {
                _due[steam] = _frame + _afterFrames;
                Write("redirect-scheduled", "steamId", steam.ToString(), "to", _target ?? string.Empty,
                    "inSeconds", (_afterFrames / FramesPerSecond).ToString());
            }
        }

        // Postfix on MySession.GetWorld: the world a joining client downloads.
        // The list is copied first, so the mod never reaches the server's own
        // session or its saves.
        private static void ServedWorld(ref MyObjectBuilder_World __result)
        {
            var self = _instance;
            if (self == null || __result == null || __result.Checkpoint == null)
            {
                return;
            }

            var mods = __result.Checkpoint.Mods == null
                ? new List<MyObjectBuilder_Checkpoint.ModItem>()
                : new List<MyObjectBuilder_Checkpoint.ModItem>(__result.Checkpoint.Mods);
            var present = false;
            foreach (var mod in mods)
            {
                if (mod.PublishedFileId == self._modId)
                {
                    present = true;
                }
            }

            if (!present)
            {
                mods.Add(new MyObjectBuilder_Checkpoint.ModItem(self._modId, "Steam"));
            }

            __result.Checkpoint.Mods = mods;
            self.Write("world-served", "mods", mods.Count.ToString(), "redirectMod", self._modId.ToString(),
                "added", present ? "false" : "true");
        }

        /// <summary>
        /// protobuf-net bytes of the legacy mod's MessageBase holding a
        /// JoinServerMessage: subtype include 4 (length-delimited) wrapping
        /// Delay = 201 (varint, omitted at 0) and Address = 202 (string).
        /// SenderId (101) stays 0 and is omitted, as protobuf-net does.
        /// </summary>
        public static byte[] EncodeJoinServer(string address, int delayMs)
        {
            var inner = new List<byte>();
            if (delayMs > 0)
            {
                Varint(inner, (201UL << 3) | 0);
                Varint(inner, (ulong)delayMs);
            }

            var text = Encoding.UTF8.GetBytes(address);
            Varint(inner, (202UL << 3) | 2);
            Varint(inner, (ulong)text.Length);
            inner.AddRange(text);

            var outer = new List<byte>();
            Varint(outer, (4UL << 3) | 2);
            Varint(outer, (ulong)inner.Count);
            outer.AddRange(inner);
            return outer.ToArray();
        }

        private static void Varint(List<byte> into, ulong value)
        {
            while (value >= 0x80)
            {
                into.Add((byte)(value | 0x80));
                value >>= 7;
            }

            into.Add((byte)value);
        }

        private void Write(string name, params string[] pairs)
        {
            if (string.IsNullOrEmpty(_report))
            {
                return;
            }

            var entry = new Dictionary<string, object>();
            entry["at"] = DateTime.UtcNow.ToString("o");
            entry["event"] = name;
            for (var i = 0; i + 1 < pairs.Length; i += 2)
            {
                entry[pairs[i]] = pairs[i + 1];
            }

            lock (_gate)
            {
                try
                {
                    File.AppendAllText(_report, Json.Serialize(entry) + "\n", new UTF8Encoding(false));
                }
                catch
                {
                    // the report is evidence only; never break the tick for it
                }
            }
        }

        public void Dispose()
        {
            try
            {
                if (_hooked)
                {
                    if (MyMultiplayer.Static != null)
                    {
                        MyMultiplayer.Static.ClientJoined -= OnClientJoined;
                        MyMultiplayer.Static.ClientLeft -= OnClientLeft;
                    }

                    MyVisualScriptLogicProvider.PlayerSpawned -= OnPlayerSpawned;
                }

                if (_harmony != null)
                {
                    _harmony.UnpatchAll(Id);
                }
            }
            catch
            {
                // shutting down
            }

            _instance = null;
        }
    }
}
