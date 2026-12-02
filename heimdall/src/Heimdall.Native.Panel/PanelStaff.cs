using System;
using System.Collections;
using System.Collections.Generic;
using System.Globalization;
using HeimdallClient;

namespace Heimdall.Native.Panel
{
    /// <summary>
    /// L7-13: the engine-free half of the staff tools, against L5-19's slots
    /// (COMMANDS.md §24). The panel decides nothing: staff.caps passes on what
    /// the Controller says the rank may run, staff.run hands named values to
    /// Commands (which builds chat's arguments from its own form table and runs
    /// §16's path: rank, target protection, cooldown, audit), and staff.items
    /// passes on L5's item search. C# 5.
    /// </summary>
    public static class StaffWire
    {
        public const string CapsSlot = "heimdall.staff.v1.caps";
        public const string RunSlot = "heimdall.staff.v1.run";
        public const string ItemsSlot = "heimdall.staff.v1.items";
        public const string CapsSchema = "heimdall.staff.caps.v1";
        public const int Columns = 9;
        public const int MaxCommands = 200;
        public const int MaxArgs = 7;
        public const int MaxChoices = 64;
        public const int MaxRanks = 32;
        public const int MaxItems = 20;
        public const int MaxValueChars = 200;
        public const int MaxQueryChars = 40;

        /// <summary>L5's caps snapshot as the staff.caps answer (rows c, a, o, r; see HeimdallPanelStaff.cs).</summary>
        public static PanelResponse Caps(IDictionary<string, object> snapshot)
        {
            if (snapshot == null)
            {
                return new PanelResponse
                {
                    Op = HeimdallPanelMessage.OpStaffCaps,
                    Status = "unavailable",
                    Text = "Staff tools are not available on this server right now.",
                    Meta = "state=unavailable;reason=no-answer",
                    Columns = Columns,
                    Cells = new string[0]
                };
            }

            var schema = Text(snapshot, "schema");
            var state = Text(snapshot, "state");
            if (schema != CapsSchema || state != "ready" && state != "loading" && state != "unavailable")
            {
                state = "unavailable";
            }

            var cells = new List<string>();
            if (state == "ready")
            {
                var commands = snapshot.ContainsKey("commands") ? snapshot["commands"] as IEnumerable : null;
                var count = 0;
                if (commands != null)
                {
                    foreach (var item in commands)
                    {
                        var command = item as IDictionary<string, object>;
                        var name = command != null ? Text(command, "name") : string.Empty;
                        if (!ValidName(name) || ++count > MaxCommands)
                        {
                            continue;
                        }

                        Row(cells, "c", name, GridTable.Clean(Text(command, "title"), 120), GridTable.Clean(Text(command, "usage"), 120),
                            Level(Text(command, "level")), Flag(command, "staff"), Flag(command, "runnable"), Flag(command, "targetsPlayer"), Flag(command, "confirm"));
                        var args = command.ContainsKey("args") ? command["args"] as IEnumerable : null;
                        var argCount = 0;
                        if (args == null)
                        {
                            continue;
                        }

                        foreach (var argItem in args)
                        {
                            var arg = argItem as IDictionary<string, object>;
                            var argName = arg != null ? Text(arg, "name") : string.Empty;
                            if (!ValidArgName(argName) || ++argCount > MaxArgs)
                            {
                                continue;
                            }

                            Row(cells, "a", argName, Kind(Text(arg, "kind")), GridTable.Clean(Text(arg, "label"), 40), Flag(arg, "required"),
                                Number(arg, "min"), Number(arg, "max"), Number(arg, "maxChars"), string.Empty);
                            var choices = arg.ContainsKey("choices") ? arg["choices"] as IEnumerable : null;
                            if (choices == null || choices is string)
                            {
                                continue;
                            }

                            var choiceCount = 0;
                            foreach (var choice in choices)
                            {
                                var value = GridTable.Clean(Convert.ToString(choice, CultureInfo.InvariantCulture), 100);
                                if (value.Length > 0 && ++choiceCount <= MaxChoices)
                                {
                                    Row(cells, "o", value, string.Empty, string.Empty, string.Empty, string.Empty, string.Empty, string.Empty, string.Empty);
                                }
                            }
                        }
                    }
                }

                var ranks = snapshot.ContainsKey("ranks") ? snapshot["ranks"] as IEnumerable : null;
                var rankCount = 0;
                if (ranks != null && !(ranks is string))
                {
                    foreach (var rank in ranks)
                    {
                        var value = GridTable.Clean(Convert.ToString(rank, CultureInfo.InvariantCulture), 40);
                        if (value.Length > 0 && ++rankCount <= MaxRanks)
                        {
                            Row(cells, "r", value, string.Empty, string.Empty, string.Empty, string.Empty, string.Empty, string.Empty, string.Empty);
                        }
                    }
                }
            }

            return new PanelResponse
            {
                Op = HeimdallPanelMessage.OpStaffCaps,
                Status = state == "unavailable" ? "unavailable" : HeimdallPanelMessage.StatusOk,
                Text = state == "unavailable" ? "Staff tools are not available on this server right now." : string.Empty,
                Meta = "state=" + state + ";rank=" + HeimdallPanelMessage.MetaValue(GridTable.Clean(Text(snapshot, "rank"), 40))
                    + ";base=" + HeimdallPanelMessage.MetaValue(Level(Text(snapshot, "base")))
                    + ";staff=" + (state == "ready" && snapshot.ContainsKey("staff") && snapshot["staff"] is bool && (bool)snapshot["staff"] ? "1" : "0"),
                Columns = Columns,
                Cells = cells.ToArray()
            };
        }

        /// <summary>
        /// The run request from a staff.run frame: command, confirmed (0|1), then name/value pairs.
        /// The actor is the frame's network-authenticated sender, never anything in the frame.
        /// Null and a plain-words error when the frame is malformed (nothing is sent to Commands).
        /// </summary>
        public static Dictionary<string, object> Run(string[] args, ulong actor, out string error)
        {
            error = null;
            if (args == null || args.Length < 2 || args.Length % 2 != 0 || (args.Length - 2) / 2 > MaxArgs || !ValidName(args[0]) || args[1] != "0" && args[1] != "1")
            {
                error = "bad-request";
                return null;
            }

            var values = new Dictionary<string, object>();
            for (var i = 2; i < args.Length; i += 2)
            {
                var name = args[i];
                var value = args[i + 1] ?? string.Empty;
                if (!ValidArgName(name) || values.ContainsKey(name) || value.Length == 0 || value.Length > MaxValueChars || !TextOk(value))
                {
                    error = "bad-argument";
                    return null;
                }

                values[name] = value;
            }

            var request = new Dictionary<string, object>();
            request["actorSteamId"] = actor;
            request["command"] = args[0];
            request["args"] = values;
            request["confirmed"] = args[1] == "1";
            return request;
        }

        /// <summary>Commands' one answer to a run, as the staff.run answer.</summary>
        public static PanelResponse RunAnswer(IDictionary<string, object> result)
        {
            var status = Text(result, "status");
            var reason = Text(result, "reason");
            return new PanelResponse
            {
                Op = HeimdallPanelMessage.OpStaffRun,
                Status = status.Length > 0 ? status : "failed",
                Text = GridTable.Clean(Text(result, "text"), 400),
                Meta = "command=" + HeimdallPanelMessage.MetaValue(GridTable.Clean(Text(result, "command"), 64)) + ";reason=" + HeimdallPanelMessage.MetaValue(GridTable.Clean(reason, 64))
                    + ";arg=" + HeimdallPanelMessage.MetaValue(GridTable.Clean(Text(result, "arg"), 32)) + ";rank=" + HeimdallPanelMessage.MetaValue(GridTable.Clean(Text(result, "rank"), 40))
                    + ";cooldownSeconds=" + HeimdallPanelMessage.MetaValue(GridTable.Clean(Text(result, "cooldownSeconds"), 12)),
                Columns = 0,
                Cells = new string[0]
            };
        }

        /// <summary>The query from a staff.items frame (one argument, 2 to 40 characters).</summary>
        public static string ItemQuery(string[] args)
        {
            if (args == null || args.Length != 1 || args[0] == null)
            {
                return null;
            }

            var query = args[0].Trim();
            return query.Length >= 2 && query.Length <= MaxQueryChars && TextOk(query) ? query : null;
        }

        /// <summary>L5's search results as the staff.items answer: id, name.</summary>
        public static PanelResponse Items(string query, IList<IDictionary<string, object>> results)
        {
            var cells = new List<string>();
            if (results != null)
            {
                foreach (var item in results)
                {
                    var id = item != null ? GridTable.Clean(Text(item, "id"), 100) : string.Empty;
                    if (id.Length == 0 || id.IndexOf('/') <= 0 || cells.Count / 2 >= MaxItems)
                    {
                        continue;
                    }

                    cells.Add(id);
                    cells.Add(GridTable.Clean(Text(item, "name"), 60));
                }
            }

            return new PanelResponse
            {
                Op = HeimdallPanelMessage.OpStaffItems,
                Status = results == null ? "unavailable" : HeimdallPanelMessage.StatusOk,
                Text = results == null ? "The item search is not available on this server." : cells.Count == 0 ? "No items match." : string.Empty,
                Meta = "query=" + HeimdallPanelMessage.MetaValue(GridTable.Clean(query, MaxQueryChars)) + ";items=" + (cells.Count / 2).ToString(CultureInfo.InvariantCulture),
                Columns = 2,
                Cells = cells.ToArray()
            };
        }

        /// <summary>A command's wire name: <c>[a-z][a-z0-9._-]{0,63}</c>.</summary>
        public static bool ValidName(string name)
        {
            if (string.IsNullOrEmpty(name) || name.Length > 64 || name[0] < 'a' || name[0] > 'z')
            {
                return false;
            }

            foreach (var c in name)
            {
                if (!(c >= 'a' && c <= 'z' || c >= '0' && c <= '9' || c == '.' || c == '-' || c == '_'))
                {
                    return false;
                }
            }

            return true;
        }

        /// <summary>An argument's name: <c>[A-Za-z][A-Za-z0-9]{0,31}</c>.</summary>
        public static bool ValidArgName(string name)
        {
            if (string.IsNullOrEmpty(name) || name.Length > 32 || !char.IsLetter(name[0]) || name[0] > 'z')
            {
                return false;
            }

            foreach (var c in name)
            {
                if (!(c >= 'a' && c <= 'z' || c >= 'A' && c <= 'Z' || c >= '0' && c <= '9'))
                {
                    return false;
                }
            }

            return true;
        }

        /// <summary>No quote, backslash, control or bidi character: what §24.3 refuses.</summary>
        public static bool TextOk(string text)
        {
            foreach (var c in text)
            {
                if (c == '"' || c == '\\' || c < 0x20 || c == 0x7F || (c >= 0x80 && c <= 0x9F) || (c >= 0x200B && c <= 0x200F)
                    || (c >= 0x202A && c <= 0x202E) || (c >= 0x2066 && c <= 0x2069) || c == 0xFEFF || c == 0x061C)
                {
                    return false;
                }
            }

            return true;
        }

        private static readonly string[] Kinds = { "player", "steamId", "minutes", "reason", "text", "entity", "item", "amount", "rank", "choice", "words" };

        /// <summary>A kind the panel knows, or "words" (one line of text) for anything newer.</summary>
        private static string Kind(string kind)
        {
            return Array.IndexOf(Kinds, kind) >= 0 ? kind : "words";
        }

        private static string Level(string level)
        {
            return level == "player" || level == "moderator" || level == "admin" || level == "owner" ? level : GridTable.Clean(level, 20);
        }

        private static void Row(List<string> cells, params string[] row)
        {
            cells.AddRange(row);
        }

        private static string Flag(IDictionary<string, object> map, string key)
        {
            object value;
            return map.TryGetValue(key, out value) && value is bool && (bool)value ? "1" : "0";
        }

        private static string Number(IDictionary<string, object> map, string key)
        {
            object value;
            if (!map.TryGetValue(key, out value) || value == null || value is bool)
            {
                return string.Empty;
            }

            long number;
            try
            {
                number = Convert.ToInt64(value, CultureInfo.InvariantCulture);
            }
            catch (Exception)
            {
                return string.Empty;
            }

            return number.ToString(CultureInfo.InvariantCulture);
        }

        private static string Text(IDictionary<string, object> map, string key)
        {
            object value;
            return map != null && map.TryGetValue(key, out value) && value != null ? Convert.ToString(value, CultureInfo.InvariantCulture) : string.Empty;
        }
    }
}
