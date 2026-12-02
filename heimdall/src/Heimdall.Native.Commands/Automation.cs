using System;
using System.Collections;
using System.Collections.Generic;
using System.Globalization;

namespace Heimdall.Native.Commands
{
    public sealed class AutoEntry
    {
        public string Id;
        public string Command;
        public string Text;
        public long EverySeconds;
        public long OffsetSeconds;
    }

    /// <summary>
    /// The Controller's operator settings (GET /v1/commands/settings,
    /// heimdall.command-settings.v1), parsed once by the worker and published as
    /// an immutable snapshot. Engine-free.
    /// </summary>
    public sealed class CommandSettings
    {
        public bool Loaded;
        public string Motd = string.Empty;
        public bool VotesEnabled = true;
        public int ThresholdPercent = 60;
        public int MinimumVoters = 2;
        public int DurationSeconds = 60;
        public int CooldownSeconds = 600;
        public float DayTime;
        public string RestartMode = "request";
        public bool AutoEnabled;
        public List<AutoEntry> Auto = new List<AutoEntry>();
        public bool JoinMotd = true;
        public int JoinWaitSeconds = 90;

        /// <summary>L5-18: when the panel opens its Welcome page (<c>join.welcome</c>): first, every or off.</summary>
        public string JoinWelcome = WelcomeRules.First;

        /// <summary>Slice D: rebroadcast global chat through the Controller's chat bus.</summary>
        public bool ChatBus;

        /// <summary>Put before a remote author's name; {node} is the origin node.</summary>
        public string ChatPrefix = "[{node}]";

        /// <summary>L7: the operator's per-command cooldown for SDK commands (extensions.cooldownSeconds).</summary>
        public Dictionary<string, int> ExtensionCooldowns = new Dictionary<string, int>(StringComparer.Ordinal);

        /// <summary>The operator's cooldown for <paramref name="wireName"/>, or -1 for the registered one.</summary>
        public int ExtensionCooldown(string wireName)
        {
            int seconds;
            return wireName != null && ExtensionCooldowns.TryGetValue(wireName, out seconds) ? seconds : -1;
        }
        /// <summary>Slice H: shared faction respawn.</summary>
        public RespawnSettings Respawn = new RespawnSettings();

        /// <summary>L5-10: the PvE this node enforces (the Controller's <c>pveHere</c>); off when absent.</summary>
        public PveSettings Pve = PveSettings.Off;

        /// <summary>L5-11: the panel's Fix and Games switches (the Controller's <c>panel</c> key).</summary>
        public PanelSettings Panel = PanelSettings.Default;

        /// <summary>
        /// L5-19: the owner's list for the staff page's <c>give</c> picker
        /// (<c>staff.giveItems</c>). The built-in list when the Controller sends none.
        /// </summary>
        public List<string> GiveItems = new List<string>(DefaultGiveItems);

        /// <summary>The Controller's default (<c>commands_settings.rs</c> <c>DEFAULT_GIVE_ITEMS</c>).</summary>
        public static readonly string[] DefaultGiveItems =
        {
            "Component/SteelPlate", "Component/InteriorPlate", "Component/Construction", "Component/MetalGrid",
            "Component/SmallTube", "Component/LargeTube", "Component/Motor", "Component/Computer", "Component/Display",
            "Component/BulletproofGlass", "Component/Girder", "Component/PowerCell", "Component/SolarCell",
            "Component/RadioCommunication", "Component/Detector", "Component/Thrust", "Component/Reactor",
            "Component/Superconductor", "Ingot/Iron", "Ingot/Nickel", "Ingot/Silicon", "Ingot/Cobalt", "Ingot/Magnesium",
            "Ingot/Silver", "Ingot/Gold", "Ingot/Platinum", "Ingot/Uranium", "Ore/Iron", "Ore/Ice", "Ore/Stone"
        };

        public static CommandSettings Parse(Dictionary<string, object> json)
        {
            return Parse(json, null);
        }

        /// <summary>
        /// Parse a settings answer. <paramref name="previous"/> supplies the last good value for
        /// a key that is present but invalid (today only <c>panel</c>); null means the defaults.
        /// </summary>
        public static CommandSettings Parse(Dictionary<string, object> json, CommandSettings previous)
        {
            var settings = new CommandSettings();
            if (json == null)
            {
                return settings;
            }

            settings.Loaded = true;
            settings.Motd = Text(json, "motd");
            var votes = Child(json, "votes");
            if (votes != null)
            {
                settings.VotesEnabled = Flag(votes, "enabled", true);
                settings.ThresholdPercent = (int)Number(votes, "thresholdPercent", 60);
                settings.MinimumVoters = (int)Number(votes, "minimumVoters", 2);
                settings.DurationSeconds = (int)Number(votes, "durationSeconds", 60);
                settings.CooldownSeconds = (int)Number(votes, "cooldownSeconds", 600);
                settings.DayTime = (float)Number(votes, "dayTime", 0);
                settings.RestartMode = Text(votes, "restartMode") == "exit" ? "exit" : "request";
            }

            var auto = Child(json, "auto");
            if (auto != null)
            {
                settings.AutoEnabled = Flag(auto, "enabled", false);
                object entries;
                if (auto.TryGetValue("entries", out entries) && entries is ArrayList)
                {
                    foreach (var item in (ArrayList)entries)
                    {
                        var entry = item as Dictionary<string, object>;
                        if (entry == null)
                        {
                            continue;
                        }

                        var parsed = new AutoEntry
                        {
                            Id = Text(entry, "id"),
                            Command = Text(entry, "command"),
                            Text = Text(entry, "text"),
                            EverySeconds = (long)Number(entry, "everySeconds", 0),
                            OffsetSeconds = (long)Number(entry, "offsetSeconds", 0)
                        };
                        // The Controller validated these; re-check what the scheduler relies on.
                        if (parsed.Id.Length > 0 && parsed.EverySeconds >= 10 && parsed.OffsetSeconds >= 0 &&
                            parsed.OffsetSeconds < parsed.EverySeconds && (parsed.Command == "say" || parsed.Command == "save"))
                        {
                            settings.Auto.Add(parsed);
                        }
                    }
                }
            }

            var chat = Child(json, "chat");
            if (chat != null)
            {
                settings.ChatBus = Flag(chat, "bus", false);
                settings.ChatPrefix = Text(chat, "prefix");
            }

            var extensions = Child(json, "extensions");
            var cooldowns = extensions != null ? Child(extensions, "cooldownSeconds") : null;
            if (cooldowns != null)
            {
                foreach (var pair in cooldowns)
                {
                    var seconds = Number(cooldowns, pair.Key, -1);
                    if (pair.Key.StartsWith("ext.", StringComparison.Ordinal) && seconds >= 0 && seconds <= 3600 && seconds == Math.Floor(seconds))
                    {
                        settings.ExtensionCooldowns[pair.Key] = (int)seconds;
                    }
                }
            }
            settings.Respawn = RespawnSettings.Parse(Child(json, "respawn"));
            settings.Pve = PveSettings.Parse(Child(json, "pveHere"));
            settings.Panel = PanelSettings.Parse(json, previous != null ? previous.Panel : PanelSettings.Default);

            var staff = Child(json, "staff");
            object items;
            if (staff != null && staff.TryGetValue("giveItems", out items) && items is ArrayList)
            {
                settings.GiveItems = new List<string>();
                foreach (var item in (ArrayList)items)
                {
                    var id = item as string;
                    if (StaffForms.ValidItemId(id) && !settings.GiveItems.Contains(id) && settings.GiveItems.Count < 64)
                    {
                        settings.GiveItems.Add(id);
                    }
                }
            }

            var join = Child(json, "join");
            if (join != null)
            {
                settings.JoinMotd = Flag(join, "motd", true);
                settings.JoinWaitSeconds = (int)Number(join, "waitSeconds", 90);
                settings.JoinWelcome = WelcomeRules.Mode(Text(join, "welcome"));
            }

            return settings;
        }

        private static Dictionary<string, object> Child(Dictionary<string, object> json, string key)
        {
            object value;
            return json.TryGetValue(key, out value) ? value as Dictionary<string, object> : null;
        }

        private static string Text(Dictionary<string, object> json, string key)
        {
            object value;
            return json.TryGetValue(key, out value) && value is string ? (string)value : string.Empty;
        }

        private static bool Flag(Dictionary<string, object> json, string key, bool fallback)
        {
            object value;
            return json.TryGetValue(key, out value) && value is bool ? (bool)value : fallback;
        }

        private static double Number(Dictionary<string, object> json, string key, double fallback)
        {
            object value;
            if (!json.TryGetValue(key, out value) || value == null)
            {
                return fallback;
            }

            try
            {
                return Convert.ToDouble(value, CultureInfo.InvariantCulture);
            }
            catch (Exception)
            {
                return fallback;
            }
        }
    }

    /// <summary>
    /// Auto-commands: each entry fires once per slot
    /// floor((t - offset) / every). A newly seen entry waits for its next slot,
    /// so a restart or a settings change never fires a backlog. Engine-free.
    /// </summary>
    public sealed class AutoSchedule
    {
        private readonly Dictionary<string, long> _lastSlot = new Dictionary<string, long>();

        public List<AutoEntry> Due(IList<AutoEntry> entries, long nowUnixSeconds)
        {
            var due = new List<AutoEntry>();
            var seen = new HashSet<string>();
            foreach (var entry in entries)
            {
                var key = entry.Id + "|" + entry.Command + "|" + entry.EverySeconds + "|" + entry.OffsetSeconds + "|" + entry.Text;
                seen.Add(key);
                var slot = (long)Math.Floor((nowUnixSeconds - entry.OffsetSeconds) / (double)entry.EverySeconds);
                long last;
                if (!_lastSlot.TryGetValue(key, out last))
                {
                    _lastSlot[key] = slot;
                    continue;
                }

                if (slot > last)
                {
                    _lastSlot[key] = slot;
                    due.Add(entry);
                }
            }

            var stale = new List<string>();
            foreach (var key in _lastSlot.Keys)
            {
                if (!seen.Contains(key))
                {
                    stale.Add(key);
                }
            }

            foreach (var key in stale)
            {
                _lastSlot.Remove(key);
            }

            return due;
        }
    }

    public enum VoteState
    {
        Open,
        Passed,
        Failed
    }

    /// <summary>
    /// One vote at a time (restart or day). Only online players may vote; the
    /// starter's vote is a yes. It passes once yes &gt;= max(minimumVoters,
    /// ceil(online * threshold%)), and fails when it expires. Each kind has a
    /// cooldown after it ends. Engine-free: the tick supplies "online".
    /// </summary>
    public sealed class VoteBook
    {
        private readonly Dictionary<string, long> _cooldownUntil = new Dictionary<string, long>();
        private readonly Dictionary<ulong, bool> _ballots = new Dictionary<ulong, bool>();

        public string Kind { get; private set; }
        public long EndsAtMs { get; private set; }

        public bool Active
        {
            get { return Kind != null; }
        }

        public int Yes
        {
            get
            {
                var yes = 0;
                foreach (var ballot in _ballots.Values)
                {
                    if (ballot)
                    {
                        yes++;
                    }
                }

                return yes;
            }
        }

        public int No
        {
            get { return _ballots.Count - Yes; }
        }

        public static int Needed(CommandSettings settings, int online)
        {
            var share = (int)Math.Ceiling(online * settings.ThresholdPercent / 100.0);
            return Math.Max(settings.MinimumVoters, Math.Max(1, share));
        }

        /// <summary>Null on success, else the refusal text.</summary>
        public string Start(string kind, ulong starter, CommandSettings settings, long nowMs)
        {
            if (!settings.VotesEnabled)
            {
                return "Votes are disabled on this server.";
            }

            if (kind != "restart" && kind != "day")
            {
                return "Usage: !vote restart | !vote day | !vote yes | !vote no";
            }

            if (Active)
            {
                return "A " + Kind + " vote is already running; answer with !vote yes or !vote no.";
            }

            long until;
            if (_cooldownUntil.TryGetValue(kind, out until) && until > nowMs)
            {
                return "A " + kind + " vote ran recently; wait " + ((until - nowMs + 999) / 1000) + " s.";
            }

            Kind = kind;
            EndsAtMs = nowMs + settings.DurationSeconds * 1000L;
            _ballots.Clear();
            _ballots[starter] = true;
            return null;
        }

        public string Cast(ulong voter, bool yes)
        {
            if (!Active)
            {
                return "No vote is running.";
            }

            _ballots[voter] = yes;
            return null;
        }

        /// <summary>Only ballots of players still online count.</summary>
        public VoteState Evaluate(CommandSettings settings, ICollection<ulong> online, long nowMs)
        {
            if (!Active)
            {
                return VoteState.Failed;
            }

            var stale = new List<ulong>();
            foreach (var voter in _ballots.Keys)
            {
                if (!online.Contains(voter))
                {
                    stale.Add(voter);
                }
            }

            foreach (var voter in stale)
            {
                _ballots.Remove(voter);
            }

            if (Yes >= Needed(settings, online.Count))
            {
                return VoteState.Passed;
            }

            return nowMs >= EndsAtMs ? VoteState.Failed : VoteState.Open;
        }

        public void End(CommandSettings settings, long nowMs)
        {
            if (Kind != null)
            {
                _cooldownUntil[Kind] = nowMs + settings.CooldownSeconds * 1000L;
            }

            Kind = null;
            _ballots.Clear();
        }
    }

    /// <summary>
    /// The AppDomain-slot contract other plugins implement (COMMANDS.md section 10).
    /// No assembly reference in either direction.
    /// </summary>
    public static class Extensions
    {
        public const string HandlerSlotPrefix = "heimdall.commands.handler.v1:";
        public const string ArchiverSlot = "heimdall.commands.archiver.v1";
        public const string RequestSchema = "heimdall.commands.request.v1";
        public const string ArchiveRequestSchema = "heimdall.commands.archive-request.v1";
        public const int DeadlineSeconds = 300;

        public static Action<IDictionary<string, object>, Action<IDictionary<string, object>>> Handler(string wireName)
        {
            return AppDomain.CurrentDomain.GetData(HandlerSlotPrefix + wireName) as Action<IDictionary<string, object>, Action<IDictionary<string, object>>>;
        }

        public static Action<IDictionary<string, object>, Action<IDictionary<string, object>>> Archiver()
        {
            return AppDomain.CurrentDomain.GetData(ArchiverSlot) as Action<IDictionary<string, object>, Action<IDictionary<string, object>>>;
        }

        public static string Text(IDictionary<string, object> data, string key, int max)
        {
            object value;
            var text = data != null && data.TryGetValue(key, out value) && value != null ? Convert.ToString(value, CultureInfo.InvariantCulture) : string.Empty;
            return text.Length <= max ? text : text.Substring(0, max);
        }

        public static bool Flag(IDictionary<string, object> data, string key)
        {
            object value;
            return data != null && data.TryGetValue(key, out value) && value is bool && (bool)value;
        }

        /// <summary>long[], List&lt;long&gt; or any IEnumerable of numbers.</summary>
        public static HashSet<long> Ids(IDictionary<string, object> data, string key)
        {
            var set = new HashSet<long>();
            object value;
            if (data == null || !data.TryGetValue(key, out value) || !(value is IEnumerable) || value is string)
            {
                return set;
            }

            foreach (var item in (IEnumerable)value)
            {
                try
                {
                    set.Add(Convert.ToInt64(item, CultureInfo.InvariantCulture));
                }
                catch (Exception)
                {
                    return new HashSet<long>();
                }
            }

            return set;
        }

        /// <summary>
        /// The delete rule: the archive is verified and covers exactly the grids
        /// Commands asked to archive.
        /// </summary>
        public static string ArchiveRefusal(IDictionary<string, object> result, ICollection<long> requested)
        {
            if (result == null)
            {
                return "archive-no-result";
            }

            if (!Flag(result, "verified"))
            {
                return "archive-unverified";
            }

            if (Text(result, "archiveId", 128).Length == 0)
            {
                return "archive-no-id";
            }

            var archived = Ids(result, "archivedEntityIds");
            if (!archived.SetEquals(requested))
            {
                return "archive-set-mismatch";
            }

            return null;
        }
    }
    /// <summary>
    /// L5-11: the panel's settings from the Controller's <c>panel</c> key
    /// (<c>PUT /v1/panel/settings</c>, L7): the Fix and Games switches, and (L7-07b) an optional
    /// spawn point and keep limit. A missing key is the defaults (Fix on, Games off, no spawn,
    /// no limit). A key that is present but malformed keeps the last good value, so a bad write
    /// never flips a switch.
    /// </summary>
    public sealed class PanelSettings
    {
        /// <summary>Largest <c>keepLimitHours</c>: one week (L7-10). A stored larger whole number is read as this.</summary>
        public const double MaxKeepLimitHours = 168;

        public static readonly PanelSettings Default = new PanelSettings(true, false, null, null, "default");

        public readonly bool FixEnabled;
        public readonly bool GamesEnabled;

        /// <summary>World position {x, y, z}, or null when unset.</summary>
        public readonly double[] Spawn;

        /// <summary>A whole number of hours from 0 to 168, or null when unset.</summary>
        public readonly double? KeepLimitHours;

        /// <summary>default, controller, or kept (invalid value; the last good one stays).</summary>
        public readonly string Source;

        public PanelSettings(bool fixEnabled, bool gamesEnabled, string source)
            : this(fixEnabled, gamesEnabled, null, null, source)
        {
        }

        public PanelSettings(bool fixEnabled, bool gamesEnabled, double[] spawn, double? keepLimitHours, string source)
        {
            FixEnabled = fixEnabled;
            GamesEnabled = gamesEnabled;
            Spawn = spawn != null && spawn.Length == 3 ? new[] { spawn[0], spawn[1], spawn[2] } : null;
            KeepLimitHours = keepLimitHours;
            Source = source ?? "default";
        }

        /// <summary>
        /// Read <c>panel</c> from a settings answer. Every field is optional and takes its default.
        /// <c>fixEnabled</c> and <c>gamesEnabled</c> are booleans; <c>spawn</c> is null or
        /// <c>{x, y, z}</c> with three finite numbers; <c>keepLimitHours</c> is null or a whole
        /// number from 0 to 168, and a larger whole number is read as 168 (L7-10: clamped, not
        /// refused, so one field never drops the whole panel row). A field this build doesn't know is ignored (forward compatibility);
        /// a known field of the wrong shape, or a panel that isn't an object, keeps <paramref name="lastGood"/>.
        /// </summary>
        public static PanelSettings Parse(Dictionary<string, object> settings, PanelSettings lastGood)
        {
            lastGood = lastGood ?? Default;
            object raw;
            if (settings == null || !settings.TryGetValue("panel", out raw) || raw == null)
            {
                return Default;
            }

            var panel = raw as Dictionary<string, object>;
            if (panel == null)
            {
                return Kept(lastGood);
            }

            var fix = true;
            var games = false;
            double[] spawn = null;
            double? hours = null;
            foreach (var pair in panel)
            {
                switch (pair.Key)
                {
                    case "fixEnabled":
                        if (!(pair.Value is bool))
                        {
                            return Kept(lastGood);
                        }

                        fix = (bool)pair.Value;
                        break;
                    case "gamesEnabled":
                        if (!(pair.Value is bool))
                        {
                            return Kept(lastGood);
                        }

                        games = (bool)pair.Value;
                        break;
                    case "spawn":
                        if (pair.Value != null && !TryPoint(pair.Value as Dictionary<string, object>, out spawn))
                        {
                            return Kept(lastGood);
                        }

                        break;
                    case "keepLimitHours":
                        if (pair.Value != null)
                        {
                            double value;
                            if (!TryNumber(pair.Value, out value) || value < 0 || value != Math.Floor(value))
                            {
                                return Kept(lastGood);
                            }

                            hours = Math.Min(value, MaxKeepLimitHours);
                        }

                        break;
                    default:
                        // Forward compatibility: a field this build doesn't know is ignored.
                        break;
                }
            }

            return new PanelSettings(fix, games, spawn, hours, "controller");
        }

        /// <summary>Exactly x, y and z, each a finite number.</summary>
        private static bool TryPoint(Dictionary<string, object> point, out double[] spawn)
        {
            spawn = null;
            if (point == null || point.Count != 3)
            {
                return false;
            }

            var xyz = new double[3];
            var names = new[] { "x", "y", "z" };
            for (var i = 0; i < 3; i++)
            {
                object value;
                if (!point.TryGetValue(names[i], out value) || !TryNumber(value, out xyz[i]))
                {
                    return false;
                }
            }

            spawn = xyz;
            return true;
        }

        /// <summary>A finite JSON number (the serializer gives int, long, decimal or double); never a string or bool.</summary>
        private static bool TryNumber(object value, out double number)
        {
            number = 0;
            if (value is int || value is long || value is decimal || value is double || value is float)
            {
                number = Convert.ToDouble(value, CultureInfo.InvariantCulture);
                return !double.IsNaN(number) && !double.IsInfinity(number);
            }

            return false;
        }

        private static PanelSettings Kept(PanelSettings lastGood)
        {
            return new PanelSettings(lastGood.FixEnabled, lastGood.GamesEnabled, lastGood.Spawn, lastGood.KeepLimitHours, "kept");
        }

        /// <summary>
        /// The slot's answer, a fresh dictionary each call: <c>fixEnabled</c> and <c>gamesEnabled</c>
        /// (bool), <c>spawn</c> (double[3] or null) and <c>keepLimitHours</c> (double or null).
        /// </summary>
        public IDictionary<string, object> ToDictionary()
        {
            return new Dictionary<string, object>(StringComparer.Ordinal)
            {
                { "fixEnabled", FixEnabled },
                { "gamesEnabled", GamesEnabled },
                { "spawn", Spawn != null ? new[] { Spawn[0], Spawn[1], Spawn[2] } : null },
                { "keepLimitHours", KeepLimitHours.HasValue ? (object)KeepLimitHours.Value : null },
            };
        }

        /// <summary>Same switches, spawn and limit (the source is ignored).</summary>
        public bool SameSwitches(PanelSettings other)
        {
            if (other == null || other.FixEnabled != FixEnabled || other.GamesEnabled != GamesEnabled || other.KeepLimitHours != KeepLimitHours)
            {
                return false;
            }

            if (Spawn == null || other.Spawn == null)
            {
                return Spawn == null && other.Spawn == null;
            }

            return other.Spawn[0] == Spawn[0] && other.Spawn[1] == Spawn[1] && other.Spawn[2] == Spawn[2];
        }

        public string Describe()
        {
            return "fix=" + (FixEnabled ? "on" : "off") + ",games=" + (GamesEnabled ? "on" : "off")
                + ",spawn=" + (Spawn != null ? Number(Spawn[0]) + " " + Number(Spawn[1]) + " " + Number(Spawn[2]) : "none")
                + ",keepLimitHours=" + (KeepLimitHours.HasValue ? Number(KeepLimitHours.Value) : "none");
        }

        private static string Number(double value)
        {
            return value.ToString("R", CultureInfo.InvariantCulture);
        }
    }
}
