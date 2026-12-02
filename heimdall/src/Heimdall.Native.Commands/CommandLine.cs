using System;
using System.Collections.Generic;
using System.Globalization;
using System.Text;

namespace Heimdall.Native.Commands
{
    /// <summary>One command spec. Mirrors the Controller catalogue (controller/src/commands.rs).</summary>
    public sealed class CommandSpec
    {
        public string Name;
        public string Usage;
        public string Summary;
        public int MinArgs;
        public int MaxArgs;
        public int CooldownSeconds;

        public CommandSpec(string name, string usage, string summary, int minArgs, int maxArgs, int cooldownSeconds)
        {
            Name = name;
            Usage = usage;
            Summary = summary;
            MinArgs = minArgs;
            MaxArgs = maxArgs;
            CooldownSeconds = cooldownSeconds;
        }
    }

    /// <summary>
    /// The slice A command set. Wire names are the chat words joined by '.'
    /// ("!grids list" is "grids.list"). The Controller decides who may run
    /// each one; the plugin only checks shape and cooldown.
    /// </summary>
    public static class CommandCatalog
    {
        public const int MaxArgs = 16;
        public const int MaxArgChars = 256;
        public const int MaxMessageChars = 1024;

        private static readonly CommandSpec[] Specs =
        {
            new CommandSpec("help", "!help [command]", "List the commands your rank may use.", 0, 2, 0),
            new CommandSpec("motd", "!motd", "Show the message of the day.", 0, 0, 0),
            new CommandSpec("players", "!players", "List online players.", 0, 0, 2),
            new CommandSpec("kick", "!kick <player> [reason]", "Disconnect a player.", 1, MaxArgs, 0),
            new CommandSpec("ban", "!ban <player|steamId> [reason]", "Ban a player and disconnect them.", 1, MaxArgs, 0),
            new CommandSpec("unban", "!unban <steamId>", "Lift a ban.", 1, 1, 0),
            new CommandSpec("mute", "!mute <player|steamId> [minutes] [reason]", "Stop a player's global chat on every server.", 1, MaxArgs, 0),
            new CommandSpec("unmute", "!unmute <player|steamId>", "Lift a chat mute.", 1, 1, 0),
            new CommandSpec("tp", "!tp <player> | !tp <player> here | !tp <x> <y> <z>", "Teleport.", 1, 3, 3),
            new CommandSpec("grids.list", "!grids list [player]", "List grids, optionally by owner.", 0, 1, 5),
            new CommandSpec("grids.stop", "!grids stop <entityId|name>", "Stop a grid and its physical group.", 1, 1, 2),
            new CommandSpec("grids.delete", "!grids delete <entityId|name>", "Archive a grid group (verified), then delete it.", 1, 1, 5),
            new CommandSpec("say", "!say <text>", "Broadcast a server message.", 1, MaxArgs, 2),
            new CommandSpec("save", "!save", "Save the world and confirm it reached disk.", 0, 0, 30),
            new CommandSpec("give", "!give <player> <Type/Subtype> [amount]", "Put items in a player's inventory.", 2, 3, 2),
            new CommandSpec("promote", "!promote <player|steamId> [rank]", "Raise a player's rank (never to or above your own).", 1, 2, 2),
            new CommandSpec("demote", "!demote <player|steamId> [rank]", "Lower a player's rank.", 1, 2, 2),
            new CommandSpec("vote", "!vote restart | !vote day | !vote yes | !vote no", "Start or answer a vote.", 1, 1, 3),
            new CommandSpec("backup.list", "!backup list [player|steamId]", "List grid backups.", 0, 1, 5),
            new CommandSpec("backup.restore", "!backup restore <archiveId> [here]", "Restore a grid backup.", 1, 2, 10),
            new CommandSpec("kits.list", "!kits list", "List the kits you can claim now.", 0, 0, 2),
            new CommandSpec("kits.claim", "!kits claim <kitId> [revision]", "Claim a kit: its price comes from your credits.", 1, 2, 3)
        };

        public static IEnumerable<CommandSpec> All
        {
            get { return Specs; }
        }

        public static CommandSpec Find(string name)
        {
            foreach (var spec in Specs)
            {
                if (spec.Name == name)
                {
                    return spec;
                }
            }

            return null;
        }
    }

    /// <summary>A parsed "!command args".</summary>
    public sealed class ParsedCommand
    {
        public string Name;
        public string[] Args;
        public string Raw;

        /// <summary>The chat form of a wire name: "grids.list" is "grids list", "ext.sample.hello" is "sample hello".</summary>
        public static string ChatName(string wireName)
        {
            var name = wireName.StartsWith("ext.", StringComparison.Ordinal) ? wireName.Substring(4) : wireName;
            return name.Replace('.', ' ');
        }

        /// <summary>The arguments after <paramref name="skip"/> joined by single spaces.</summary>
        public string Rest(int skip)
        {
            if (Args == null || skip >= Args.Length)
            {
                return string.Empty;
            }

            var parts = new string[Args.Length - skip];
            Array.Copy(Args, skip, parts, 0, parts.Length);
            return string.Join(" ", parts);
        }
    }

    /// <summary>
    /// Chat parsing: '!' prefix, whitespace-separated words, "double quotes"
    /// group words, '\"' inside quotes is a literal quote. Errors are reply
    /// texts, never exceptions.
    /// </summary>
    public static class CommandParser
    {
        public const char Prefix = '!';

        /// <summary>True when the text is meant for this plugin (so it is hidden from global chat).</summary>
        public static bool IsCommand(string text)
        {
            if (string.IsNullOrEmpty(text))
            {
                return false;
            }

            var trimmed = text.TrimStart();
            return trimmed.Length > 1 && trimmed[0] == Prefix && !char.IsWhiteSpace(trimmed[1]) && trimmed[1] != Prefix;
        }

        public static bool TryParse(string text, out ParsedCommand command, out string error)
        {
            return TryParse(text, null, out command, out error);
        }

        /// <summary>
        /// <paramref name="extensions"/> resolves SDK commands: <c>!&lt;plugin&gt; &lt;name&gt;</c>
        /// is looked up as <c>ext.&lt;plugin&gt;.&lt;name&gt;</c> when no built-in command matches.
        /// </summary>
        public static bool TryParse(string text, Func<string, CommandSpec> extensions, out ParsedCommand command, out string error)
        {
            command = null;
            error = null;
            if (!IsCommand(text))
            {
                error = "not-a-command";
                return false;
            }

            if (text.Length > CommandCatalog.MaxMessageChars)
            {
                error = "Command too long.";
                return false;
            }

            List<string> words;
            if (!Split(text.Trim().Substring(1), out words, out error))
            {
                return false;
            }

            if (words.Count == 0)
            {
                error = "Empty command. Try !help.";
                return false;
            }

            var name = words[0].ToLowerInvariant();
            var first = 1;
            if (name == "kit")
            {
                name = "kits";
            }

            if (name == "kits" && words.Count < 2)
            {
                error = "Usage: !kits list | !kits claim <kitId>. The kits are also in the Heimdall panel.";
                return false;
            }

            if (name == "grids" || name == "backup" || name == "kits")
            {
                if (words.Count < 2)
                {
                    error = name == "grids"
                        ? "Usage: !grids list [player] | !grids stop <entityId|name> | !grids delete <entityId|name>"
                        : "Usage: !backup list [player|steamId] | !backup restore <archiveId> [here]";
                    return false;
                }

                name = name + "." + words[1].ToLowerInvariant();
                first = 2;
            }

            var spec = CommandCatalog.Find(name);
            if (spec == null && extensions != null && first == 1 && words.Count >= 2)
            {
                spec = extensions("ext." + name + "." + words[1].ToLowerInvariant());
                if (spec != null)
                {
                    name = spec.Name;
                    first = 2;
                }
            }

            if (spec == null)
            {
                error = "Unknown command !" + name.Replace('.', ' ') + ". Try !help.";
                return false;
            }

            var args = words.GetRange(first, words.Count - first).ToArray();
            if (args.Length < spec.MinArgs || args.Length > spec.MaxArgs || args.Length > CommandCatalog.MaxArgs)
            {
                error = "Usage: " + spec.Usage;
                return false;
            }

            foreach (var arg in args)
            {
                if (arg.Length > CommandCatalog.MaxArgChars)
                {
                    error = "Argument too long.";
                    return false;
                }
            }

            command = new ParsedCommand { Name = name, Args = args, Raw = text.Trim() };
            return true;
        }

        private static bool Split(string text, out List<string> words, out string error)
        {
            words = new List<string>();
            error = null;
            var current = new StringBuilder();
            var quoted = false;
            var inWord = false;
            for (var i = 0; i < text.Length; i++)
            {
                var c = text[i];
                if (quoted)
                {
                    if (c == '\\' && i + 1 < text.Length && text[i + 1] == '"')
                    {
                        current.Append('"');
                        i++;
                    }
                    else if (c == '"')
                    {
                        quoted = false;
                    }
                    else
                    {
                        current.Append(c);
                    }

                    continue;
                }

                if (c == '"')
                {
                    quoted = true;
                    inWord = true;
                }
                else if (char.IsWhiteSpace(c))
                {
                    if (inWord)
                    {
                        words.Add(current.ToString());
                        current.Length = 0;
                        inWord = false;
                    }
                }
                else if (char.IsControl(c))
                {
                    error = "Control characters are not allowed.";
                    return false;
                }
                else
                {
                    current.Append(c);
                    inWord = true;
                }
            }

            if (quoted)
            {
                error = "Unclosed quote.";
                return false;
            }

            if (inWord)
            {
                words.Add(current.ToString());
            }

            return true;
        }

        /// <summary>A Steam ID: nonzero decimal u64 without leading zeros (the Controller's subject rule).</summary>
        public static bool IsSteamId(string value)
        {
            if (string.IsNullOrEmpty(value) || value.Length > 20 || value[0] == '0')
            {
                return false;
            }

            foreach (var c in value)
            {
                if (c < '0' || c > '9')
                {
                    return false;
                }
            }

            ulong id;
            return ulong.TryParse(value, NumberStyles.None, CultureInfo.InvariantCulture, out id) && id != 0;
        }

        /// <summary>"!tp x y z": three finite invariant-culture numbers.</summary>
        public static bool TryCoordinates(string[] args, out double x, out double y, out double z)
        {
            x = y = z = 0;
            return args != null && args.Length == 3 &&
                   TryNumber(args[0], out x) && TryNumber(args[1], out y) && TryNumber(args[2], out z);
        }

        private static bool TryNumber(string text, out double value)
        {
            return double.TryParse(text, NumberStyles.Float, CultureInfo.InvariantCulture, out value) &&
                   !double.IsNaN(value) && !double.IsInfinity(value) && Math.Abs(value) < 1e9;
        }
    }

    /// <summary>
    /// Per-actor, per-command cooldowns. Checked and started together on the tick when
    /// a command is accepted (L5-15), and given back if it is then not run.
    /// </summary>
    public sealed class Cooldowns
    {
        private readonly Dictionary<string, long> _until = new Dictionary<string, long>();
        private readonly object _gate = new object();

        /// <summary>
        /// L7: the operator's cooldown for a command name, or a negative value for
        /// the spec's own (the extensions setting's cooldownSeconds). Applies to
        /// chat and to the player panel, which share this one instance.
        /// </summary>
        public Func<string, int> Override;

        public int Seconds(CommandSpec spec)
        {
            if (spec == null)
            {
                return 0;
            }

            var custom = Override != null ? Override(spec.Name) : -1;
            return custom >= 0 ? custom : spec.CooldownSeconds;
        }

        /// <summary>Seconds left, or 0 when the command may run at <paramref name="nowMs"/>.</summary>
        public int Remaining(string actor, CommandSpec spec, long nowMs)
        {
            if (Seconds(spec) <= 0)
            {
                return 0;
            }

            lock (_gate)
            {
                long until;
                if (!_until.TryGetValue(actor + "|" + spec.Name, out until) || until <= nowMs)
                {
                    return 0;
                }

                return (int)((until - nowMs + 999) / 1000);
            }
        }

        public void Start(string actor, CommandSpec spec, long nowMs)
        {
            long until;
            TryStart(actor, spec, nowMs, out until);
        }

        /// <summary>
        /// L5-15 (L9-01 #15): check and start in one step, when the command is accepted.
        /// Before, the cooldown started only when the Controller's answer was executed, so
        /// several quick commands all passed the check. Returns the seconds left (0 = it
        /// may run, and the cooldown has started); <paramref name="until"/> is what to
        /// hand to <see cref="Release"/> if the command is then not run. 0 when the
        /// command has no cooldown.
        /// </summary>
        public int TryStart(string actor, CommandSpec spec, long nowMs, out long until)
        {
            until = 0;
            var seconds = Seconds(spec);
            if (seconds <= 0)
            {
                return 0;
            }

            var key = actor + "|" + spec.Name;
            lock (_gate)
            {
                long current;
                if (_until.TryGetValue(key, out current) && current > nowMs)
                {
                    return (int)((current - nowMs + 999) / 1000);
                }

                if (_until.Count > 4096)
                {
                    _until.Clear();
                }

                until = nowMs + seconds * 1000L;
                _until[key] = until;
                return 0;
            }
        }

        /// <summary>
        /// L5-15: the command started at <paramref name="until"/> was not run (refused,
        /// denied, not authorized, busy): give the cooldown back, unless a later start
        /// has replaced it.
        /// </summary>
        public void Release(string actor, CommandSpec spec, long until)
        {
            if (spec == null || until == 0)
            {
                return;
            }

            var key = actor + "|" + spec.Name;
            lock (_gate)
            {
                long current;
                if (_until.TryGetValue(key, out current) && current == until)
                {
                    _until.Remove(key);
                }
            }
        }
    }

    /// <summary>
    /// L5-15 (L9-01 #10): one chat author cannot crowd everyone else out of the shared
    /// command inbox. Each author has at most <see cref="MaxQueuedPerAuthor"/> '!'
    /// messages waiting, and a token bucket (<see cref="Burst"/>, one more every
    /// <see cref="RefillMs"/>). A refused author is told and reported at most once per
    /// <see cref="NoticeMs"/>, with the count dropped meanwhile, so a flood can't flood
    /// the report log either. Thread-safe. The console (author 0) isn't gated here.
    /// </summary>
    public sealed class ChatRateGate
    {
        public const int MaxQueuedPerAuthor = 4;
        public const int Burst = 8;
        public const long RefillMs = 1000;
        public const long NoticeMs = 10000;
        public const int MaxAuthors = 4096;

        private sealed class Bucket
        {
            public double Tokens;
            public long LastMs;
            public int Queued;
            public long NoticeAtMs = long.MinValue;
            public int Dropped;
        }

        private readonly Dictionary<ulong, Bucket> _buckets = new Dictionary<ulong, Bucket>();
        private readonly object _gate = new object();

        /// <summary>
        /// Null when admitted (now counted as queued until <see cref="Done"/>); else why
        /// not: "queued" (too many waiting) or "rate" (too many too fast).
        /// </summary>
        public string Admit(ulong author, long nowMs)
        {
            lock (_gate)
            {
                Bucket bucket;
                if (!_buckets.TryGetValue(author, out bucket))
                {
                    if (_buckets.Count >= MaxAuthors)
                    {
                        Prune();
                    }

                    bucket = new Bucket { Tokens = Burst, LastMs = nowMs };
                    _buckets[author] = bucket;
                }

                if (nowMs > bucket.LastMs)
                {
                    bucket.Tokens = Math.Min(Burst, bucket.Tokens + (nowMs - bucket.LastMs) / (double)RefillMs);
                    bucket.LastMs = nowMs;
                }

                string refused = null;
                if (bucket.Queued >= MaxQueuedPerAuthor)
                {
                    refused = "queued";
                }
                else if (bucket.Tokens < 1)
                {
                    refused = "rate";
                }

                if (refused != null)
                {
                    bucket.Dropped++;
                    return refused;
                }

                bucket.Tokens -= 1;
                bucket.Queued++;
                return null;
            }
        }

        /// <summary>One of the author's messages left the inbox.</summary>
        public void Done(ulong author)
        {
            lock (_gate)
            {
                Bucket bucket;
                if (_buckets.TryGetValue(author, out bucket) && bucket.Queued > 0)
                {
                    bucket.Queued--;
                }
            }
        }

        /// <summary>
        /// True when the refused author should be told (and the refusal reported) now;
        /// <paramref name="dropped"/> is how many were refused since the last notice.
        /// </summary>
        public bool TakeNotice(ulong author, long nowMs, out int dropped)
        {
            dropped = 0;
            lock (_gate)
            {
                Bucket bucket;
                if (!_buckets.TryGetValue(author, out bucket))
                {
                    return false;
                }

                if (bucket.NoticeAtMs != long.MinValue && nowMs - bucket.NoticeAtMs < NoticeMs)
                {
                    return false;
                }

                bucket.NoticeAtMs = nowMs;
                dropped = bucket.Dropped;
                bucket.Dropped = 0;
                return true;
            }
        }

        public int Authors
        {
            get
            {
                lock (_gate)
                {
                    return _buckets.Count;
                }
            }
        }

        /// <summary>At <see cref="MaxAuthors"/>: forget every author with nothing waiting.</summary>
        private void Prune()
        {
            var idle = new List<ulong>();
            foreach (var pair in _buckets)
            {
                if (pair.Value.Queued == 0)
                {
                    idle.Add(pair.Key);
                }
            }

            foreach (var author in idle)
            {
                _buckets.Remove(author);
            }
        }
    }
}
