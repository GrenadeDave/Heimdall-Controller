using System;
using System.Collections;
using System.Collections.Generic;
using System.Globalization;

namespace Heimdall.Native.Commands
{
    /// <summary>One field of a staff form (COMMANDS.md section 24.3).</summary>
    public sealed class StaffArg
    {
        public string Name;
        public string Kind;
        public string Label;
        public bool Required;
        public long? Min;
        public long? Max;
        public int MaxChars;
        public List<string> Choices;

        public StaffArg Copy()
        {
            var copy = (StaffArg)MemberwiseClone();
            copy.Choices = Choices != null ? new List<string>(Choices) : null;
            return copy;
        }

        public IDictionary<string, object> ToDictionary()
        {
            var entry = new Dictionary<string, object>(StringComparer.Ordinal);
            entry["name"] = Name;
            entry["kind"] = Kind;
            entry["label"] = Label;
            entry["required"] = Required;
            if (Min.HasValue)
            {
                entry["min"] = Min.Value;
            }

            if (Max.HasValue)
            {
                entry["max"] = Max.Value;
            }

            if (MaxChars > 0)
            {
                entry["maxChars"] = MaxChars;
            }

            if (Choices != null)
            {
                entry["choices"] = new List<string>(Choices);
            }

            return entry;
        }
    }

    /// <summary>A command's staff form: its fields in order, and whether the panel must confirm.</summary>
    public sealed class StaffForm
    {
        public string Command;
        public List<StaffArg> Args = new List<StaffArg>();
        public bool Confirm;
    }

    /// <summary>What a staff run sends to chat's path, or why it was refused.</summary>
    public sealed class StaffPlan
    {
        public string Command;
        public string[] Arguments;
        /// <summary>For an <c>ext.*</c> command whose first field is a player: the authorize <c>targetSubject</c>.</summary>
        public string TargetSubject;
        /// <summary>The Steam ID the command acts on, if any (for the plain-words answer).</summary>
        public string Subject;
        /// <summary>Set when refused: <c>not-runnable</c>, <c>confirm-required</c> or <c>invalid-arg</c>.</summary>
        public string Refusal;
        public string Arg;
        public string Text;

        public bool Refused
        {
            get { return Refusal != null; }
        }
    }

    /// <summary>
    /// L5-19 (COMMANDS.md section 24): the staff tools' forms and checks.
    /// Engine-free, C# 5. The panel never builds chat text: <see cref="Plan"/>
    /// checks the named values against the form in this table (never one from
    /// the client) and turns them into chat's argument list.
    /// </summary>
    public static class StaffForms
    {
        public const string CapsSchema = "heimdall.staff.caps.v1";
        public const string Origin = "panel-staff";
        public const int MaxTextChars = 200;
        public const long MaxMuteMinutes = 30 * 24 * 60;
        public const long MaxGiveAmount = 1000000;
        public const int MaxDeclaredArgs = 8;
        public const int MaxLabelChars = 48;
        public const int MaxChoices = 32;
        public const int MaxItemIdChars = 96;

        public static readonly string[] Kinds =
        {
            "player", "steamId", "minutes", "reason", "text", "entity", "item", "amount", "rank", "choice", "words"
        };

        /// <summary>Commands with their own panel page: listed in caps, never run here.</summary>
        public static readonly string[] OwnPage = { "help", "motd", "players", "vote", "backup.list", "backup.restore", "kits.list", "kits.claim" };

        private static readonly Dictionary<string, StaffForm> Table = BuildTable();

        /// <summary>The built-in form for <paramref name="command"/>, or null (not runnable here).</summary>
        public static StaffForm Builtin(string command)
        {
            StaffForm form;
            return command != null && Table.TryGetValue(command, out form) ? form : null;
        }

        public static IEnumerable<string> BuiltinNames
        {
            get { return Table.Keys; }
        }

        /// <summary>The form an <c>ext.*</c> command gets when its plugin declared none: one optional <c>words</c> field.</summary>
        public static StaffForm DefaultExtension(string command)
        {
            var form = new StaffForm { Command = command };
            form.Args.Add(Arg("words", "words", "Arguments", false, null, null, MaxTextChars));
            return form;
        }

        /// <summary>
        /// An SDK command's staff form: its declared fields (<see cref="ParseDeclared"/>),
        /// or one optional <c>words</c> field when it declared none or broke a rule.
        /// </summary>
        public static StaffForm ExtensionForm(ExtensionCommand extension)
        {
            if (extension == null)
            {
                return null;
            }

            var declared = extension.DeclaredArgs != null ? ParseDeclared(extension.DeclaredArgs) : null;
            var form = declared == null ? DefaultExtension(extension.Spec.Name) : new StaffForm { Command = extension.Spec.Name };
            form.Confirm = extension.Confirm;
            if (declared != null)
            {
                form.Args.AddRange(declared);
            }

            return form;
        }

        /// <summary>Does the first field name a player (target protection applies)?</summary>
        public static bool TargetsPlayer(StaffForm form)
        {
            return form != null && form.Args.Count > 0 && (form.Args[0].Kind == "player" || form.Args[0].Kind == "steamId");
        }

        /// <summary>
        /// L5-20 (L9-14 #6): the player an <c>ext.*</c> command names, worked out by the
        /// server from the command's own declared form on every path (chat, the section 16
        /// invoke slot, the staff slot), never from the client. When the first declared field
        /// is <c>player</c> or <c>steamId</c>, the first argument is the target: a Steam ID as
        /// it is, or (kind <c>player</c> only) an online player's name through
        /// <paramref name="onlineSteamId"/>. A target that can't be worked out is refused, so
        /// target protection can't be dodged by naming the player some other way.
        /// No first argument, or a form that names no player: no target, and true.
        /// </summary>
        public static bool ExtensionTarget(StaffForm form, string[] args, Func<string, string> onlineSteamId, out string subject, out string error)
        {
            subject = null;
            error = null;
            if (!TargetsPlayer(form) || args == null || args.Length == 0 || string.IsNullOrEmpty(args[0]))
            {
                return true;
            }

            if (CommandParser.IsSteamId(args[0]))
            {
                subject = args[0];
                return true;
            }

            if (form.Args[0].Kind == "player" && onlineSteamId != null)
            {
                var found = onlineSteamId(args[0]);
                if (CommandParser.IsSteamId(found))
                {
                    subject = found;
                    return true;
                }

                error = "That player isn't on this server.";
                return false;
            }

            error = "Name the player by Steam ID (the number from !players).";
            return false;
        }

        private static Dictionary<string, StaffForm> BuildTable()
        {
            var table = new Dictionary<string, StaffForm>(StringComparer.Ordinal);
            Add(table, "kick", true, Arg("player", "player", "Player", true), Reason());
            Add(table, "ban", true, Arg("player", "steamId", "Player", true), Reason());
            Add(table, "unban", false, Arg("player", "steamId", "Player", true));
            Add(table, "mute", false, Arg("player", "steamId", "Player", true),
                Arg("minutes", "minutes", "Minutes (empty: until lifted)", false, 1, MaxMuteMinutes, 0), Reason());
            Add(table, "unmute", false, Arg("player", "steamId", "Player", true));
            var mode = Arg("mode", "choice", "Teleport", false);
            mode.Choices = new List<string> { "to", "here" };
            Add(table, "tp", false, Arg("player", "player", "Player", true), mode);
            Add(table, "grids.list", false, Arg("owner", "steamId", "Owner (empty: all)", false));
            Add(table, "grids.stop", false, Arg("grid", "entity", "Grid", true));
            Add(table, "grids.delete", true, Arg("grid", "entity", "Grid", true));
            Add(table, "say", false, Arg("text", "text", "Message", true, null, null, MaxTextChars));
            Add(table, "save", false);
            Add(table, "give", true, Arg("player", "player", "Player", true), Arg("item", "item", "Item", true),
                Arg("amount", "amount", "Amount", false, 1, MaxGiveAmount, 0));
            Add(table, "promote", true, Arg("player", "steamId", "Player", true), Arg("rank", "rank", "New rank (empty: one step)", false));
            Add(table, "demote", true, Arg("player", "steamId", "Player", true), Arg("rank", "rank", "New rank (empty: one step)", false));
            return table;
        }

        private static void Add(Dictionary<string, StaffForm> table, string command, bool confirm, params StaffArg[] args)
        {
            var form = new StaffForm { Command = command, Confirm = confirm };
            form.Args.AddRange(args);
            table[command] = form;
        }

        private static StaffArg Reason()
        {
            return Arg("reason", "reason", "Reason", false, null, null, MaxTextChars);
        }

        private static StaffArg Arg(string name, string kind, string label, bool required)
        {
            return Arg(name, kind, label, required, null, null, 0);
        }

        private static StaffArg Arg(string name, string kind, string label, bool required, long? min, long? max, int maxChars)
        {
            return new StaffArg { Name = name, Kind = kind, Label = label, Required = required, Min = min, Max = max, MaxChars = maxChars };
        }

        // ---- SDK declarations ------------------------------------------------------

        /// <summary>
        /// An SDK plugin's declared fields (<c>args</c> in its definition: a list of
        /// dictionaries with name, kind, label, required, min, max, maxChars, choices).
        /// Null when absent or invalid; the command then gets <see cref="DefaultExtension"/>.
        /// </summary>
        public static List<StaffArg> ParseDeclared(object value)
        {
            var list = value as IList;
            if (list == null || list.Count == 0 || list.Count > MaxDeclaredArgs)
            {
                return null;
            }

            var parsed = new List<StaffArg>();
            var names = new HashSet<string>(StringComparer.Ordinal);
            foreach (var item in list)
            {
                var entry = item as IDictionary<string, object>;
                if (entry == null)
                {
                    return null;
                }

                var arg = new StaffArg
                {
                    Name = Text(entry, "name"),
                    Kind = Text(entry, "kind"),
                    Label = Text(entry, "label"),
                    Required = Bool(entry, "required")
                };
                long number;
                if (entry.ContainsKey("min"))
                {
                    if (!TryInteger(entry["min"], out number))
                    {
                        return null;
                    }

                    arg.Min = number;
                }

                if (entry.ContainsKey("max"))
                {
                    if (!TryInteger(entry["max"], out number))
                    {
                        return null;
                    }

                    arg.Max = number;
                }

                if (entry.ContainsKey("maxChars"))
                {
                    if (!TryInteger(entry["maxChars"], out number) || number < 1 || number > MaxTextChars)
                    {
                        return null;
                    }

                    arg.MaxChars = (int)number;
                }

                object choices;
                if (entry.TryGetValue("choices", out choices) && choices != null)
                {
                    var options = choices as IList;
                    if (options == null || options.Count == 0 || options.Count > MaxChoices)
                    {
                        return null;
                    }

                    arg.Choices = new List<string>();
                    foreach (var option in options)
                    {
                        var text = option as string;
                        if (text == null || text.Length == 0 || text.Length > MaxLabelChars || !Clean(text) || text.IndexOf(' ') >= 0 || arg.Choices.Contains(text))
                        {
                            return null;
                        }

                        arg.Choices.Add(text);
                    }
                }

                if (!ValidName(arg.Name) || !names.Add(arg.Name) || Array.IndexOf(Kinds, arg.Kind) < 0 ||
                    arg.Label.Length == 0 || arg.Label.Length > MaxLabelChars || !Clean(arg.Label))
                {
                    return null;
                }

                var numeric = arg.Kind == "minutes" || arg.Kind == "amount";
                if ((arg.Min.HasValue || arg.Max.HasValue) && !numeric)
                {
                    return null;
                }

                if (numeric && arg.Min.HasValue && arg.Max.HasValue && arg.Min.Value > arg.Max.Value)
                {
                    return null;
                }

                if ((arg.Kind == "choice") != (arg.Choices != null))
                {
                    return null;
                }

                if (arg.MaxChars > 0 && arg.Kind != "text" && arg.Kind != "reason" && arg.Kind != "words")
                {
                    return null;
                }

                if ((arg.Kind == "text" || arg.Kind == "reason" || arg.Kind == "words") && arg.MaxChars == 0)
                {
                    arg.MaxChars = MaxTextChars;
                }

                parsed.Add(arg);
            }

            // Words take the rest of the line, so they come last.
            for (var i = 0; i < parsed.Count - 1; i++)
            {
                if (parsed[i].Kind == "words")
                {
                    return null;
                }
            }

            return parsed;
        }

        private static bool ValidName(string name)
        {
            if (string.IsNullOrEmpty(name) || name.Length > 24 || name[0] < 'a' || name[0] > 'z')
            {
                return false;
            }

            foreach (var c in name)
            {
                if (!((c >= 'a' && c <= 'z') || (c >= 'A' && c <= 'Z') || (c >= '0' && c <= '9')))
                {
                    return false;
                }
            }

            return true;
        }

        // ---- a run ---------------------------------------------------------------------

        /// <summary>
        /// Check a staff run's named values against <paramref name="form"/> (the
        /// built-in table's, or the SDK registration's; never the client's) and
        /// build chat's argument list. <paramref name="itemKnown"/> says whether an
        /// item id is a physical item in this world (null: shape only).
        /// </summary>
        public static StaffPlan Plan(StaffForm form, IDictionary<string, object> values, bool confirmed, Func<string, bool> itemKnown)
        {
            var plan = new StaffPlan { Command = form != null ? form.Command : null };
            if (form == null)
            {
                return Refuse(plan, "not-runnable", null, "That command can't be run from the panel.");
            }

            if (form.Confirm && !confirmed)
            {
                return Refuse(plan, "confirm-required", null, "Confirm this command first.");
            }

            values = values ?? new Dictionary<string, object>();
            foreach (var key in values.Keys)
            {
                if (!HasArg(form, key))
                {
                    return Refuse(plan, "invalid-arg", key, "The panel sent a field this command doesn't have.");
                }
            }

            var words = new List<string>();
            var missing = (StaffArg)null;
            foreach (var arg in form.Args)
            {
                object raw;
                values.TryGetValue(arg.Name, out raw);
                List<string> parts;
                string problem;
                if (!Value(arg, raw, itemKnown, out parts, out problem))
                {
                    return Refuse(plan, "invalid-arg", arg.Name, problem);
                }

                if (parts.Count == 0)
                {
                    if (arg.Required)
                    {
                        return Refuse(plan, "invalid-arg", arg.Name, arg.Label + " is needed.");
                    }

                    missing = missing ?? arg;
                    continue;
                }

                // Chat's arguments are positional: an empty field can only be followed by
                // more empty ones (mute's minutes are the one built-in exception, below).
                if (missing != null && !(form.Command == "mute" && missing.Name == "minutes"))
                {
                    return Refuse(plan, "invalid-arg", missing.Name, "Fill in " + missing.Label + " too.");
                }

                if ((arg.Kind == "player" || arg.Kind == "steamId") && plan.Subject == null)
                {
                    plan.Subject = parts[0];
                }

                words.AddRange(parts);
            }

            if (form.Command == "tp")
            {
                // The form says to or here; chat says "<player>" or "<player> here".
                if (words.Count == 2)
                {
                    if (words[1] == "to")
                    {
                        words.RemoveAt(1);
                    }
                }
            }

            if (form.Command == "mute" && missing != null && missing.Name == "minutes" && words.Count > 1)
            {
                // Without minutes, a reason that starts with a number would be read as minutes.
                long ignored;
                var first = words[1].Split(' ')[0];
                if (long.TryParse(first, NumberStyles.AllowLeadingSign, CultureInfo.InvariantCulture, out ignored))
                {
                    return Refuse(plan, "invalid-arg", "reason", "Without minutes, a reason can't start with a number.");
                }
            }

            if (words.Count > CommandCatalog.MaxArgs)
            {
                return Refuse(plan, "invalid-arg", form.Args.Count > 0 ? form.Args[form.Args.Count - 1].Name : null, "Too many words.");
            }

            plan.Arguments = words.ToArray();
            if (form.Command.StartsWith("ext.", StringComparison.Ordinal) && TargetsPlayer(form) && plan.Arguments.Length > 0)
            {
                plan.TargetSubject = plan.Arguments[0];
            }

            return plan;
        }

        private static bool HasArg(StaffForm form, string name)
        {
            foreach (var arg in form.Args)
            {
                if (arg.Name == name)
                {
                    return true;
                }
            }

            return false;
        }

        private static StaffPlan Refuse(StaffPlan plan, string refusal, string arg, string text)
        {
            plan.Refusal = refusal;
            plan.Arg = arg;
            plan.Text = text;
            return plan;
        }

        /// <summary>One field's value as chat words: none when empty, one, or several for <c>words</c>.</summary>
        private static bool Value(StaffArg arg, object raw, Func<string, bool> itemKnown, out List<string> parts, out string problem)
        {
            parts = new List<string>();
            problem = null;
            if (raw == null || (raw is string && ((string)raw).Trim().Length == 0))
            {
                return true;
            }

            long number;
            string text;
            switch (arg.Kind)
            {
                case "player":
                case "steamId":
                    text = AsText(raw);
                    if (text == null || !CommandParser.IsSteamId(text))
                    {
                        problem = "Pick a player (a Steam ID).";
                        return false;
                    }

                    parts.Add(text);
                    return true;
                case "minutes":
                case "amount":
                    if (!TryInteger(raw, out number) || (arg.Min.HasValue && number < arg.Min.Value) || (arg.Max.HasValue && number > arg.Max.Value))
                    {
                        problem = arg.Label + " must be a whole number" + Range(arg) + ".";
                        return false;
                    }

                    parts.Add(number.ToString(CultureInfo.InvariantCulture));
                    return true;
                case "entity":
                    text = AsText(raw);
                    if (text == null || !long.TryParse(text, NumberStyles.AllowLeadingSign, CultureInfo.InvariantCulture, out number) || number == 0)
                    {
                        problem = "Pick a grid (an entity ID).";
                        return false;
                    }

                    parts.Add(number.ToString(CultureInfo.InvariantCulture));
                    return true;
                case "item":
                    text = raw as string;
                    if (text == null || !ValidItemId(text) || (itemKnown != null && !itemKnown(text)))
                    {
                        problem = "That item isn't in this world.";
                        return false;
                    }

                    parts.Add(text);
                    return true;
                case "rank":
                    text = raw as string;
                    if (text == null || !ValidRankName(text))
                    {
                        problem = "Pick a rank.";
                        return false;
                    }

                    parts.Add(text);
                    return true;
                case "choice":
                    text = raw as string;
                    if (text == null || arg.Choices == null || !arg.Choices.Contains(text))
                    {
                        problem = "Pick one of the choices.";
                        return false;
                    }

                    parts.Add(text);
                    return true;
                case "reason":
                case "text":
                case "words":
                    text = raw as string;
                    var most = arg.MaxChars > 0 ? arg.MaxChars : MaxTextChars;
                    if (text == null || !Clean(text))
                    {
                        problem = arg.Label + " can't hold quotes, backslashes or line breaks.";
                        return false;
                    }

                    text = text.Trim();
                    if (text.Length > most)
                    {
                        problem = arg.Label + " is longer than " + most + " characters.";
                        return false;
                    }

                    if (arg.Kind == "words")
                    {
                        parts.AddRange(text.Split(new[] { ' ', '\t' }, StringSplitOptions.RemoveEmptyEntries));
                    }
                    else
                    {
                        parts.Add(text);
                    }

                    return true;
                default:
                    problem = "Unknown field.";
                    return false;
            }
        }

        private static string Range(StaffArg arg)
        {
            if (arg.Min.HasValue && arg.Max.HasValue)
            {
                return " from " + arg.Min.Value.ToString("N0", CultureInfo.InvariantCulture) + " to " + arg.Max.Value.ToString("N0", CultureInfo.InvariantCulture);
            }

            if (arg.Min.HasValue)
            {
                return " of at least " + arg.Min.Value.ToString(CultureInfo.InvariantCulture);
            }

            return arg.Max.HasValue ? " of at most " + arg.Max.Value.ToString(CultureInfo.InvariantCulture) : string.Empty;
        }

        /// <summary>No quote, backslash or control character (they would change how chat splits the words).</summary>
        public static bool Clean(string text)
        {
            if (text == null)
            {
                return false;
            }

            foreach (var c in text)
            {
                if (c == '"' || c == '\\' || char.IsControl(c))
                {
                    return false;
                }
            }

            return true;
        }

        /// <summary><c>Type/Subtype</c>, as the Controller's <c>staff.giveItems</c> check.</summary>
        public static bool ValidItemId(string id)
        {
            if (string.IsNullOrEmpty(id) || id.Length > MaxItemIdChars)
            {
                return false;
            }

            var slash = id.IndexOf('/');
            if (slash <= 0 || slash == id.Length - 1 || id.IndexOf('/', slash + 1) >= 0 || !char.IsLetter(id[0]) || id[0] > 'z')
            {
                return false;
            }

            foreach (var c in id)
            {
                if (!(c == '/' || c == '_' || c == '.' || c == '-' || (c >= 'a' && c <= 'z') || (c >= 'A' && c <= 'Z') || (c >= '0' && c <= '9')))
                {
                    return false;
                }
            }

            return true;
        }

        /// <summary><c>[a-z0-9_-]{1,32}</c>, as the Controller's rank names.</summary>
        public static bool ValidRankName(string name)
        {
            if (string.IsNullOrEmpty(name) || name.Length > 32)
            {
                return false;
            }

            foreach (var c in name)
            {
                if (!((c >= 'a' && c <= 'z') || (c >= '0' && c <= '9') || c == '_' || c == '-'))
                {
                    return false;
                }
            }

            return true;
        }

        // ---- plain words -----------------------------------------------------------

        /// <summary>
        /// A Controller refusal as one sentence for the player. <paramref name="target"/>
        /// is the player the command acts on (a name, or empty).
        /// </summary>
        public static string DeniedText(string reason, string target)
        {
            var who = string.IsNullOrEmpty(target) ? "That player" : target;
            switch (reason ?? string.Empty)
            {
                case "rank-too-low":
                case "denied-by-rank":
                case "internal-command":
                    return "Your rank can't do that.";
                case "target-outranks":
                    return who + "'s rank is equal to or above yours.";
                case "actor-banned":
                    return "You are banned on this cluster.";
                case "disabled-by-operator":
                    return "The server owner has turned that command off.";
                case "rank-above-caller":
                    return "You can't give a rank as high as your own, or one that grants something you can't do.";
                case "owner-by-operator-only":
                    return "Only the server owner can make someone an owner.";
                case "no-change":
                    return who + " already has that rank.";
                case "not-a-promotion":
                    return "That rank isn't above " + who + "'s rank.";
                case "not-a-demotion":
                    return "That rank isn't below " + who + "'s rank.";
                case "already-highest":
                    return who + " can't be promoted further.";
                case "already-lowest":
                    return who + " can't be demoted further.";
                case "unknown-rank":
                    return "There is no rank by that name.";
                default:
                    return "Not allowed.";
            }
        }

        /// <summary>A subtype split into words for a label: <c>Component/SteelPlate</c> is "Steel Plate".</summary>
        public static string ItemLabel(string id)
        {
            var slash = id == null ? -1 : id.IndexOf('/');
            var subtype = slash >= 0 ? id.Substring(slash + 1) : id ?? string.Empty;
            var text = new System.Text.StringBuilder();
            for (var i = 0; i < subtype.Length; i++)
            {
                var c = subtype[i];
                if (c == '_' || c == '-')
                {
                    text.Append(' ');
                    continue;
                }

                if (i > 0 && char.IsUpper(c) && (char.IsLower(subtype[i - 1]) || (i + 1 < subtype.Length && char.IsLower(subtype[i + 1]) && char.IsUpper(subtype[i - 1]))))
                {
                    text.Append(' ');
                }

                text.Append(c);
            }

            return text.ToString().Trim();
        }

        // ---- values ------------------------------------------------------------------

        private static string AsText(object raw)
        {
            if (raw is string)
            {
                return ((string)raw).Trim();
            }

            if (raw is ulong || raw is long || raw is int || raw is uint)
            {
                return Convert.ToString(raw, CultureInfo.InvariantCulture);
            }

            return null;
        }

        internal static bool TryInteger(object raw, out long number)
        {
            number = 0;
            if (raw is long || raw is int || raw is short || raw is uint)
            {
                number = Convert.ToInt64(raw, CultureInfo.InvariantCulture);
                return true;
            }

            if (raw is ulong)
            {
                if ((ulong)raw > long.MaxValue)
                {
                    return false;
                }

                number = (long)(ulong)raw;
                return true;
            }

            if (raw is double || raw is float || raw is decimal)
            {
                var value = Convert.ToDouble(raw, CultureInfo.InvariantCulture);
                if (double.IsNaN(value) || double.IsInfinity(value) || Math.Floor(value) != value || Math.Abs(value) > 9e15)
                {
                    return false;
                }

                number = (long)value;
                return true;
            }

            var text = raw as string;
            return text != null && long.TryParse(text.Trim(), NumberStyles.AllowLeadingSign, CultureInfo.InvariantCulture, out number);
        }

        private static string Text(IDictionary<string, object> entry, string key)
        {
            object value;
            return entry.TryGetValue(key, out value) && value is string ? (string)value : string.Empty;
        }

        private static bool Bool(IDictionary<string, object> entry, string key)
        {
            object value;
            return entry.TryGetValue(key, out value) && value is bool && (bool)value;
        }
    }
}
