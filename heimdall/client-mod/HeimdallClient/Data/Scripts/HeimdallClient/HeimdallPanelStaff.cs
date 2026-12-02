using System;
using System.Collections.Generic;
using System.Globalization;
using System.Text;

namespace HeimdallClient
{
    /// <summary>
    /// L7-13: the engine-free half of the staff tools on the Admin page and the
    /// Commands page (the panel's !help), built from L5-19's slots (COMMANDS.md
    /// §24). The server decides everything: this only reads what the rank may
    /// run, draws a form for it and sends named values back. Shared with the
    /// server plugin's tests; no game types, C# 5.
    ///
    /// The caps answer (op staff.caps) is a table of 9 columns whose first cell
    /// says what the row is:
    ///   c  name, title, usage, level, staff, runnable, targetsPlayer, confirm
    ///   a  name, kind, label, required, min, max, maxChars   (an argument of the last c)
    ///   o  value                                              (a choice of the last a)
    ///   r  rank                                               (a rank promote and demote may set)
    /// Meta: state, rank, base, staff.
    /// </summary>
    public sealed class StaffArg
    {
        public string Name = string.Empty;
        public string Kind = string.Empty;
        public string Label = string.Empty;
        public bool Required;
        public long Min = long.MinValue;
        public long Max = long.MaxValue;
        public int MaxChars = StaffView.DefaultMaxChars;
        public readonly List<string> Choices = new List<string>();
    }

    public sealed class StaffCommand
    {
        public string Name = string.Empty;
        public string Title = string.Empty;
        public string Usage = string.Empty;
        public string Level = string.Empty;
        public bool Staff;
        public bool Runnable;
        public bool TargetsPlayer;
        public bool Confirm;
        public readonly List<StaffArg> Args = new List<StaffArg>();

        /// <summary>The panel group, worked out from the name (caps has no group field).</summary>
        public string Group
        {
            get { return StaffView.Group(Name, Staff); }
        }
    }

    public sealed class StaffCaps
    {
        public const int Columns = 9;
        public string State = "loading";
        public string Rank = string.Empty;
        public string Base = string.Empty;
        public bool Staff;
        public readonly List<StaffCommand> Commands = new List<StaffCommand>();
        public readonly List<string> Ranks = new List<string>();

        public bool Ready
        {
            get { return State == "ready"; }
        }

        public StaffCommand Find(string name)
        {
            foreach (var command in Commands)
            {
                if (command.Name == name)
                {
                    return command;
                }
            }

            return null;
        }

        /// <summary>The runnable commands of one group, in caps order.</summary>
        public List<StaffCommand> Tools(string group, bool forPlayer)
        {
            var tools = new List<StaffCommand>();
            foreach (var command in Commands)
            {
                if (command.Runnable && command.Group == group && StaffView.ForPlayer(command) == forPlayer)
                {
                    tools.Add(command);
                }
            }

            return tools;
        }

        /// <summary>Reads the plugin's staff.caps answer. Anything it can't read is left out, never guessed.</summary>
        public static StaffCaps Read(PanelResponse response)
        {
            var caps = new StaffCaps();
            if (response == null)
            {
                return caps;
            }

            var meta = HeimdallPanelMessage.ParseMeta(response.Meta);
            string value;
            caps.State = meta.TryGetValue("state", out value) && value.Length > 0 ? value : response.Status == HeimdallPanelMessage.StatusOk ? "ready" : "unavailable";
            caps.Rank = meta.TryGetValue("rank", out value) ? value : string.Empty;
            caps.Base = meta.TryGetValue("base", out value) ? value : string.Empty;
            caps.Staff = meta.TryGetValue("staff", out value) && value == "1";
            if (response.Columns != Columns)
            {
                return caps;
            }

            StaffCommand command = null;
            StaffArg arg = null;
            for (var row = 0; row < response.Rows; row++)
            {
                switch (response.Cell(row, 0))
                {
                    case "c":
                        command = new StaffCommand
                        {
                            Name = response.Cell(row, 1),
                            Title = response.Cell(row, 2),
                            Usage = response.Cell(row, 3),
                            Level = response.Cell(row, 4),
                            Staff = response.Cell(row, 5) == "1",
                            Runnable = response.Cell(row, 6) == "1",
                            TargetsPlayer = response.Cell(row, 7) == "1",
                            Confirm = response.Cell(row, 8) == "1"
                        };
                        arg = null;
                        if (command.Name.Length > 0)
                        {
                            caps.Commands.Add(command);
                        }

                        break;
                    case "a":
                        if (command == null)
                        {
                            break;
                        }

                        arg = new StaffArg
                        {
                            Name = response.Cell(row, 1),
                            Kind = response.Cell(row, 2),
                            Label = response.Cell(row, 3),
                            Required = response.Cell(row, 4) == "1",
                            Min = Number(response.Cell(row, 5), long.MinValue),
                            Max = Number(response.Cell(row, 6), long.MaxValue),
                            MaxChars = (int)Math.Max(1, Math.Min(StaffView.DefaultMaxChars, Number(response.Cell(row, 7), StaffView.DefaultMaxChars)))
                        };
                        if (arg.Label.Length == 0)
                        {
                            arg.Label = StaffView.Words(arg.Name);
                        }

                        command.Args.Add(arg);
                        break;
                    case "o":
                        if (arg != null && response.Cell(row, 1).Length > 0)
                        {
                            arg.Choices.Add(response.Cell(row, 1));
                        }

                        break;
                    case "r":
                        if (response.Cell(row, 1).Length > 0)
                        {
                            caps.Ranks.Add(response.Cell(row, 1));
                        }

                        break;
                }
            }

            return caps;
        }

        private static long Number(string text, long fallback)
        {
            long value;
            return long.TryParse(text, NumberStyles.AllowLeadingSign, CultureInfo.InvariantCulture, out value) ? value : fallback;
        }
    }

    /// <summary>A preset button: what it says and the value it sends.</summary>
    public sealed class StaffPreset
    {
        public string Label;
        public string Value;

        public StaffPreset(string label, string value)
        {
            Label = label;
            Value = value;
        }
    }

    public static class StaffView
    {
        public const int DefaultMaxChars = 200;
        /// <summary>The wire allows 16 request arguments: command, confirmed, then 7 name/value pairs.</summary>
        public const int MaxArgs = 7;
        public const int MaxItemQuery = 40;

        public const string Moderation = "Moderation";
        public const string Grids = "Grids";
        public const string Players = "Players";
        public const string Server = "Server";
        public const string Plugin = "Plugin commands";
        public const string Everyone = "Everyone";
        public const string Panel = "Panel";

        /// <summary>The Admin page's group order; the Commands page puts Everyone first.</summary>
        public static readonly string[] Groups = { Moderation, Grids, Players, Server, Plugin };

        /// <summary>Moderation, Grids, Players, Server or Plugin commands; Everyone for a player-level command; Panel for the panel's own.</summary>
        public static string Group(string name, bool staff)
        {
            name = name ?? string.Empty;
            if (name.StartsWith("ext.panel.", StringComparison.Ordinal))
            {
                return Panel;
            }

            if (name.StartsWith("ext.", StringComparison.Ordinal))
            {
                return staff ? Plugin : Everyone;
            }

            if (!staff)
            {
                return Everyone;
            }

            switch (name)
            {
                case "kick":
                case "ban":
                case "unban":
                case "mute":
                case "unmute":
                    return Moderation;
                case "tp":
                case "give":
                case "promote":
                case "demote":
                    return Players;
            }

            return name.StartsWith("grids.", StringComparison.Ordinal) ? Grids : Server;
        }

        /// <summary>The argument the picked player fills (a first argument of kind player or steamId), or null.</summary>
        public static StaffArg PlayerArg(StaffCommand command)
        {
            return command.Args.Count > 0 && (command.Args[0].Kind == "player" || command.Args[0].Kind == "steamId") ? command.Args[0] : null;
        }

        /// <summary>Shown in a player's tools: it acts on that player, or on one of their grids.</summary>
        public static bool ForPlayer(StaffCommand command)
        {
            return PlayerArg(command) != null || command.Args.Count > 0 && command.Args[0].Kind == "entity";
        }

        /// <summary>A button's words: "grids.delete" is "Delete grid", "ext.events.start" is "Events start".</summary>
        public static string ButtonText(StaffCommand command)
        {
            switch (command.Name)
            {
                case "tp": return "Teleport";
                case "grids.list": return "List grids";
                case "grids.stop": return "Stop grid";
                case "grids.delete": return "Delete grid";
                case "say": return "Say";
            }

            var name = command.Name;
            if (name.StartsWith("ext.", StringComparison.Ordinal))
            {
                name = name.Substring(4);
            }

            return Words(name.Replace('.', ' ').Replace('-', ' ').Replace('_', ' '));
        }

        /// <summary>"SteelPlate" is "Steel plate"; "kick" is "Kick".</summary>
        public static string Words(string name)
        {
            name = (name ?? string.Empty).Trim();
            var text = new StringBuilder();
            for (var i = 0; i < name.Length; i++)
            {
                var c = name[i];
                if (i > 0 && char.IsUpper(c) && (char.IsLower(name[i - 1]) || (i + 1 < name.Length && char.IsLower(name[i + 1]) && char.IsUpper(name[i - 1]))))
                {
                    text.Append(' ');
                }

                text.Append(text.Length == 0 ? char.ToUpperInvariant(c) : c);
            }

            return text.ToString();
        }

        /// <summary>An item id "Component/SteelPlate" is labelled "Steel Plate" (its subtype split into words).</summary>
        public static string ItemLabel(string id)
        {
            id = id ?? string.Empty;
            var slash = id.LastIndexOf('/');
            var subtype = slash >= 0 ? id.Substring(slash + 1) : id;
            var text = new StringBuilder();
            for (var i = 0; i < subtype.Length; i++)
            {
                var c = subtype[i];
                if (i > 0 && (char.IsUpper(c) && (char.IsLower(subtype[i - 1]) || char.IsDigit(subtype[i - 1])) || char.IsDigit(c) && char.IsLetter(subtype[i - 1])))
                {
                    text.Append(' ');
                }

                text.Append(c == '_' ? ' ' : c);
            }

            var label = text.ToString().Trim();
            if (label.Length == 0)
            {
                return id;
            }

            // The game says "Iron Ingot" and "Iron Ore": the type tells them apart.
            var type = slash > 0 ? id.Substring(0, slash) : string.Empty;
            return type == "Ingot" || type == "Ore" ? label + " " + type : label;
        }

        /// <summary>Minutes presets inside the argument's bounds (0 = permanent only when the server allows 0).</summary>
        public static List<StaffPreset> MinutesPresets(StaffArg arg)
        {
            var all = new[]
            {
                new StaffPreset("10 min", "10"), new StaffPreset("1 hour", "60"), new StaffPreset("1 day", "1440"),
                new StaffPreset("7 days", "10080"), new StaffPreset("30 days", "43200"), new StaffPreset("Permanent", "0")
            };
            return InBounds(all, arg);
        }

        public static List<StaffPreset> AmountPresets(StaffArg arg)
        {
            var all = new[] { new StaffPreset("1", "1"), new StaffPreset("10", "10"), new StaffPreset("100", "100"), new StaffPreset("1000", "1000") };
            return InBounds(all, arg);
        }

        /// <summary>Panel-side reasons (L0: presets are the panel's). "Other" means type it, or leave it out.</summary>
        public static readonly string[] Reasons = { "Spam", "Harassment", "Griefing", "Exploits", "Cheating", "Offensive name" };

        private static List<StaffPreset> InBounds(StaffPreset[] all, StaffArg arg)
        {
            var list = new List<StaffPreset>();
            foreach (var preset in all)
            {
                var value = long.Parse(preset.Value, CultureInfo.InvariantCulture);
                if (arg == null || value >= arg.Min && value <= arg.Max)
                {
                    list.Add(preset);
                }
            }

            return list;
        }

        /// <summary>The words a choice button shows: items by subtype, everything else as given.</summary>
        public static string ChoiceText(StaffArg arg, string value)
        {
            if (arg.Kind == "item")
            {
                return ItemLabel(value);
            }

            if (arg.Kind == "choice" && arg.Name == "mode")
            {
                return value == "to" ? "Go to them" : value == "here" ? "Bring here" : Words(value);
            }

            return Words(value);
        }

        /// <summary>Kinds that need typing when no preset or picker fits.</summary>
        public static bool Typed(string kind)
        {
            return kind == "reason" || kind == "text" || kind == "words" || kind == "steamId" || kind == "entity" || kind == "minutes" || kind == "amount" || kind == "player";
        }

        /// <summary>Digits only (Steam IDs, entity IDs, minutes, amounts).</summary>
        public static bool Numeric(string kind)
        {
            return kind == "steamId" || kind == "entity" || kind == "minutes" || kind == "amount" || kind == "player";
        }

        /// <summary>
        /// What is wrong with the form, in plain words, or null when it can be sent.
        /// The server checks it all again; this only saves a round trip.
        /// </summary>
        public static string Missing(StaffCommand command, IDictionary<string, string> values)
        {
            // §24.5: a plugin's fields are positional (an empty one before a filled one is refused), and with
            // minutes left out, a reason that starts with a number would be read as the minutes.
            var positional = command.Name.StartsWith("ext.", StringComparison.Ordinal);
            StaffArg skipped = null;
            StaffArg noMinutes = null;
            foreach (var arg in command.Args)
            {
                string value;
                values.TryGetValue(arg.Name, out value);
                value = value ?? string.Empty;
                if (value.Length == 0)
                {
                    if (arg.Required)
                    {
                        return "Choose " + arg.Label.ToLowerInvariant() + " first.";
                    }

                    skipped = skipped ?? arg;
                    if (arg.Kind == "minutes")
                    {
                        noMinutes = arg;
                    }

                    continue;
                }

                if (positional && skipped != null)
                {
                    return "Fill in " + skipped.Label.ToLowerInvariant() + " too, or leave " + arg.Label.ToLowerInvariant() + " empty.";
                }

                if (noMinutes != null && (arg.Kind == "reason" || arg.Kind == "text" || arg.Kind == "words") && char.IsDigit(value[0]))
                {
                    return "Choose " + noMinutes.Label.ToLowerInvariant() + " too: a " + arg.Label.ToLowerInvariant() + " that starts with a number would be read as " + noMinutes.Label.ToLowerInvariant() + ".";
                }

                if (!PanelTextField.AllowedText(value) || value.Length > arg.MaxChars)
                {
                    return arg.Label + " can't hold quotes, backslashes or more than " + arg.MaxChars.ToString(CultureInfo.InvariantCulture) + " characters.";
                }

                if (arg.Kind == "minutes" || arg.Kind == "amount")
                {
                    long number;
                    if (!long.TryParse(value, NumberStyles.None, CultureInfo.InvariantCulture, out number) || number < arg.Min || number > arg.Max)
                    {
                        return arg.Label + " must be a whole number" + Bounds(arg) + ".";
                    }
                }
                else if (Numeric(arg.Kind))
                {
                    ulong id;
                    if (!ulong.TryParse(value, NumberStyles.None, CultureInfo.InvariantCulture, out id) || id == 0)
                    {
                        return arg.Label + " must be a number.";
                    }
                }
                else if ((arg.Kind == "choice" || arg.Kind == "rank") && arg.Choices.Count > 0 && !arg.Choices.Contains(value))
                {
                    return "Choose " + arg.Label.ToLowerInvariant() + " from the list.";
                }
            }

            return null;
        }

        private static string Bounds(StaffArg arg)
        {
            if (arg.Min != long.MinValue && arg.Max != long.MaxValue)
            {
                return " from " + arg.Min.ToString(CultureInfo.InvariantCulture) + " to " + arg.Max.ToString(CultureInfo.InvariantCulture);
            }

            return string.Empty;
        }

        /// <summary>The staff.run request: command, confirmed, then the filled values as name/value pairs in form order.</summary>
        public static string[] RunArgs(StaffCommand command, IDictionary<string, string> values, bool confirmed)
        {
            var args = new List<string> { command.Name, confirmed ? "1" : "0" };
            foreach (var arg in command.Args)
            {
                string value;
                if (values.TryGetValue(arg.Name, out value) && !string.IsNullOrEmpty(value) && args.Count < 2 + MaxArgs * 2)
                {
                    args.Add(arg.Name);
                    args.Add(value);
                }
            }

            return args.ToArray();
        }

        /// <summary>
        /// The confirm box's question: "Ban Ada? Reason: Griefing." Written here, not by the server.
        /// <paramref name="names"/> gives picked values their words (a grid's name for its ID); may be null.
        /// </summary>
        public static string Question(StaffCommand command, IDictionary<string, string> values, string playerName, IDictionary<string, string> names)
        {
            var text = new StringBuilder(ButtonText(command));
            var player = PlayerArg(command);
            if (player != null && !string.IsNullOrEmpty(playerName))
            {
                text.Append(' ').Append(playerName);
            }

            text.Append('?');
            foreach (var arg in command.Args)
            {
                string value;
                if (arg == player || !values.TryGetValue(arg.Name, out value) || string.IsNullOrEmpty(value))
                {
                    continue;
                }

                string name;
                var words = names != null && names.TryGetValue(value, out name) && !string.IsNullOrEmpty(name) ? name + " (" + value + ")" : ValueText(arg, value);
                text.Append(' ').Append(arg.Label).Append(": ").Append(words).Append('.');
            }

            if (player == null && !string.IsNullOrEmpty(playerName) && ForPlayer(command))
            {
                text.Append(" Owner: ").Append(playerName).Append('.');
            }

            switch (command.Name)
            {
                case "ban": text.Append(" They are removed and can't join any server in the cluster."); break;
                case "grids.delete": text.Append(" The grid is deleted, not backed up."); break;
                case "kick": text.Append(" They are removed from this server."); break;
            }

            return text.ToString();
        }

        public static string ValueText(StaffArg arg, string value)
        {
            if (arg.Kind == "minutes")
            {
                foreach (var preset in MinutesPresets(null))
                {
                    if (preset.Value == value)
                    {
                        return preset.Label;
                    }
                }

                return value + " min";
            }

            return arg.Kind == "item" || arg.Kind == "choice" ? ChoiceText(arg, value) : value;
        }

        /// <summary>The chat line a staff member can type instead (the fallback when the panel can't take typed text).</summary>
        public static string ChatHint(StaffCommand command, IDictionary<string, string> values)
        {
            var line = new StringBuilder("!" + (command.Name.StartsWith("ext.", StringComparison.Ordinal) ? command.Name.Substring(4).Replace('.', ' ') : command.Name.Replace('.', ' ')));
            foreach (var arg in command.Args)
            {
                string value;
                line.Append(' ').Append(values.TryGetValue(arg.Name, out value) && !string.IsNullOrEmpty(value) ? value.IndexOf(' ') >= 0 ? "\"" + value + "\"" : value : "<" + arg.Name + ">");
            }

            return line.ToString();
        }

        /// <summary>A refusal from staff.run in plain words, when the answer has no text of its own.</summary>
        public static string Refusal(string reason, string arg)
        {
            switch (reason)
            {
                case "not-runnable": return "That command can't be run from the panel; use chat.";
                case "confirm-required": return "Confirm it first.";
                case "invalid-arg": return string.IsNullOrEmpty(arg) ? "One of the values was not accepted." : "The server did not accept " + Words(arg).ToLowerInvariant() + ".";
                case "player-not-here": return "That player is not on this server any more.";
                case "target-outranks": return "That player's rank is equal to or above yours.";
                case "no-staff-slot": return "This server's Heimdall Commands has no staff tools yet.";
                default: return null;
            }
        }
    }

    /// <summary>
    /// L7-13 spike: a one-line text field fed from the game's typed characters
    /// (ModAPI IMyInput.TextInput, one frame's characters at a time). Enter,
    /// Esc and Backspace are keys the screen reads itself, so control
    /// characters in the feed are ignored. A quote, a backslash or any control
    /// character is refused, as the server refuses them (§24.3).
    /// </summary>
    public sealed class PanelTextField
    {
        private readonly StringBuilder _value = new StringBuilder();

        public PanelTextField(int maxChars, bool digits)
        {
            MaxChars = Math.Max(1, maxChars);
            Digits = digits;
        }

        public int MaxChars { get; private set; }

        public bool Digits { get; private set; }

        /// <summary>The last feed dropped a character (not allowed, or the field was full).</summary>
        public bool Refused { get; private set; }

        public string Value
        {
            get { return _value.ToString(); }
        }

        /// <summary>Adds one frame's typed characters; returns how many were taken.</summary>
        public int Feed(IEnumerable<char> typed)
        {
            Refused = false;
            var taken = 0;
            if (typed == null)
            {
                return 0;
            }

            foreach (var c in typed)
            {
                if (char.IsControl(c))
                {
                    continue; // Enter, Backspace, Tab and Esc come through the keys.
                }

                if (!Allowed(c) || Digits && (c < '0' || c > '9') || _value.Length >= MaxChars)
                {
                    Refused = true;
                    continue;
                }

                _value.Append(c);
                taken++;
            }

            return taken;
        }

        public void Backspace()
        {
            if (_value.Length > 0)
            {
                // A surrogate pair goes as one character.
                var cut = _value.Length >= 2 && char.IsLowSurrogate(_value[_value.Length - 1]) && char.IsHighSurrogate(_value[_value.Length - 2]) ? 2 : 1;
                _value.Length -= cut;
            }
        }

        public void Set(string value)
        {
            _value.Length = 0;
            Feed((value ?? string.Empty).ToCharArray());
            Refused = false;
        }

        /// <summary>The text with a caret, cut from the left so its end stays visible.</summary>
        public string Display(bool caret, int maxChars)
        {
            var text = Value + (caret ? "_" : string.Empty);
            return text.Length <= maxChars ? text : "..." + text.Substring(text.Length - maxChars + 3);
        }

        /// <summary>What the server takes in a text value: no quotes, backslashes or control or bidi characters.</summary>
        public static bool Allowed(char c)
        {
            return !(c == '"' || c == '\\' || c < 0x20 || c == 0x7F || (c >= 0x80 && c <= 0x9F) || (c >= 0x200B && c <= 0x200F)
                || (c >= 0x202A && c <= 0x202E) || (c >= 0x2066 && c <= 0x2069) || c == 0xFEFF || c == 0x061C);
        }

        public static bool AllowedText(string text)
        {
            foreach (var c in text ?? string.Empty)
            {
                if (!Allowed(c))
                {
                    return false;
                }
            }

            return true;
        }
    }

    /// <summary>A held key repeats: once at the press, then after a pause every interval (Backspace).</summary>
    public sealed class KeyRepeat
    {
        public long DelayMs = 450;
        public long IntervalMs = 45;
        private long _downAtMs = -1;
        private long _lastMs;

        /// <summary>True when the held key should act this frame.</summary>
        public bool Step(bool down, long nowMs)
        {
            if (!down)
            {
                _downAtMs = -1;
                return false;
            }

            if (_downAtMs < 0)
            {
                _downAtMs = nowMs;
                _lastMs = nowMs;
                return true;
            }

            if (nowMs - _downAtMs >= DelayMs && nowMs - _lastMs >= IntervalMs)
            {
                _lastMs = nowMs;
                return true;
            }

            return false;
        }
    }
}
