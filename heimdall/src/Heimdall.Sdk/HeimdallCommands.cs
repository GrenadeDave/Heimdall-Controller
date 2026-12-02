using System;
using System.Collections.Generic;
using System.Globalization;
using System.Threading;
using Heimdall.Sdk.Wire;

namespace Heimdall.Sdk
{
    /// <summary>The lowest rank a command needs by default. The operator may raise or lower it.</summary>
    public enum HeimdallRank
    {
        Player = 0,
        Moderator = 1,
        Admin = 2
    }

    /// <summary>
    /// A chat command a plugin offers: <c>!&lt;plugin&gt; &lt;name&gt; [args]</c>.
    /// Its wire name, used by the Controller, ranks and the audit log, is
    /// <c>ext.&lt;plugin&gt;.&lt;name&gt;</c>.
    /// </summary>
    public sealed class CommandInfo
    {
        public CommandInfo(string plugin, string name)
        {
            Plugin = plugin;
            Name = name;
            MinimumRank = HeimdallRank.Player;
            Usage = string.Empty;
            Summary = string.Empty;
        }

        /// <summary>Your plugin's chat word, <c>[a-z][a-z0-9-]{0,23}</c>, not a built-in one such as <c>grids</c>.</summary>
        public string Plugin { get; private set; }

        /// <summary>The command word after the plugin word, same rules.</summary>
        public string Name { get; private set; }

        public HeimdallRank MinimumRank { get; set; }

        /// <summary>Shown by <c>!help</c>, at most 128 characters.</summary>
        public string Usage { get; set; }

        /// <summary>At most 256 characters.</summary>
        public string Summary { get; set; }

        /// <summary>Per actor, 0 to 3600 seconds. Applied by Commands before the Controller is asked.</summary>
        public int CooldownSeconds { get; set; }

        /// <summary>
        /// L5-19: the form the player panel's staff page shows for this command
        /// (COMMANDS.md section 24.3), in chat's argument order; at most 8.
        /// Null or empty: one optional <c>words</c> field. When the first
        /// field's kind is <c>player</c> or <c>steamId</c>, that player is the
        /// command's target and a player of equal or higher rank is protected.
        /// Invalid fields are ignored (the command keeps the default form).
        /// </summary>
        public IList<CommandArg> Args { get; set; }

        /// <summary>L5-19: destructive; the panel asks "Are you sure?" before it runs it.</summary>
        public bool Confirm { get; set; }

        public string WireName
        {
            get { return SdkWire.WireName(Plugin, Name); }
        }
    }

    /// <summary>
    /// L5-19: one field of a command's staff form. <see cref="Kind"/> is one of
    /// <c>player</c>, <c>steamId</c>, <c>minutes</c>, <c>reason</c>, <c>text</c>,
    /// <c>entity</c>, <c>item</c>, <c>amount</c>, <c>rank</c>, <c>choice</c> or
    /// <c>words</c> (last only). Your handler still gets plain chat arguments.
    /// </summary>
    public sealed class CommandArg
    {
        public CommandArg(string name, string kind, string label)
        {
            Name = name;
            Kind = kind;
            Label = label;
        }

        /// <summary><c>[a-z][a-zA-Z0-9]{0,23}</c>, unique in the form.</summary>
        public string Name { get; private set; }

        public string Kind { get; private set; }

        /// <summary>At most 48 characters.</summary>
        public string Label { get; private set; }

        public bool Required { get; set; }

        /// <summary><c>minutes</c> and <c>amount</c> only.</summary>
        public long? Min { get; set; }

        /// <summary><c>minutes</c> and <c>amount</c> only.</summary>
        public long? Max { get; set; }

        /// <summary><c>reason</c>, <c>text</c> and <c>words</c> only: 1 to 200 (default 200).</summary>
        public int MaxChars { get; set; }

        /// <summary><c>choice</c> only: 1 to 32 single words.</summary>
        public IList<string> Choices { get; set; }
    }

    /// <summary>
    /// One run of your command. Commands has already checked the cooldown and
    /// had the Controller authorize it and write the audit row, so the actor
    /// may run it. Finish it exactly once with <see cref="Reply"/> or
    /// <see cref="Fail"/>, from any thread, within 300 seconds; the result is
    /// recorded as the audit outcome.
    /// </summary>
    public sealed class CommandContext
    {
        private readonly Action<IDictionary<string, object>> _callback;
        private int _completed;

        internal CommandContext(IDictionary<string, object> request, Action<IDictionary<string, object>> callback)
        {
            _callback = callback;
            RequestId = SdkWire.Text(request, "requestId");
            Command = SdkWire.Text(request, "command");
            Actor = SdkWire.Text(request, "actor");
            Rank = SdkWire.Text(request, "rank");
            ulong steam;
            ulong.TryParse(SdkWire.Text(request, "actorSteamId"), NumberStyles.None, CultureInfo.InvariantCulture, out steam);
            ActorSteamId = steam;
            long identity;
            long.TryParse(SdkWire.Text(request, "actorIdentityId"), NumberStyles.AllowLeadingSign, CultureInfo.InvariantCulture, out identity);
            ActorIdentityId = identity;
            object value;
            var args = request.TryGetValue("arguments", out value) ? value as string[] : null;
            Arguments = Array.AsReadOnly(args != null ? (string[])args.Clone() : new string[0]);
        }

        /// <summary>32 hex digits; the key of the audit row.</summary>
        public string RequestId { get; private set; }

        /// <summary>The wire name, <c>ext.&lt;plugin&gt;.&lt;name&gt;</c>.</summary>
        public string Command { get; private set; }

        /// <summary><c>console</c> or a Steam ID.</summary>
        public string Actor { get; private set; }

        /// <summary>0 for the console.</summary>
        public ulong ActorSteamId { get; private set; }

        /// <summary>0 when the actor has no identity (console, or not spawned).</summary>
        public long ActorIdentityId { get; private set; }

        /// <summary>The actor's rank name as the Controller decided it (player, moderator, admin, owner or a custom rank).</summary>
        public string Rank { get; private set; }

        /// <summary>The words after <c>!&lt;plugin&gt; &lt;name&gt;</c>.</summary>
        public IList<string> Arguments { get; private set; }

        public bool IsConsole
        {
            get { return ActorSteamId == 0; }
        }

        public bool Completed
        {
            get { return Volatile.Read(ref _completed) != 0; }
        }

        /// <summary>Success: <paramref name="text"/> (up to 2,000 characters) goes privately to the actor.</summary>
        public bool Reply(string text, string detail = null)
        {
            return Finish(true, text, detail ?? "ok");
        }

        /// <summary>Failure: the audit outcome is <c>failed</c> with <paramref name="detail"/>.</summary>
        public bool Fail(string text, string detail = null)
        {
            return Finish(false, text, detail ?? "failed");
        }

        private bool Finish(bool ok, string text, string detail)
        {
            if (Interlocked.Exchange(ref _completed, 1) != 0)
            {
                return false;
            }

            var result = new Dictionary<string, object>();
            result["ok"] = ok;
            result["reply"] = Clip(text, 2000);
            result["detail"] = Clip(detail, 500);
            _callback(result);
            return true;
        }

        private static string Clip(string text, int max)
        {
            text = text ?? string.Empty;
            return text.Length <= max ? text : text.Substring(0, max);
        }
    }

    /// <summary>
    /// Register chat commands. Registration is in memory only and costs no
    /// I/O: Commands (the host) picks it up, posts it to the Controller from
    /// its worker thread, and from then on routes the command to you after
    /// the rank check and audit. It works in either load order.
    /// </summary>
    public static class HeimdallCommands
    {
        /// <summary>True while Heimdall.Native.Commands is loaded in this server.</summary>
        public static bool HostPresent
        {
            get { return AppDomain.CurrentDomain.GetData(SdkWire.HostSlot) is string; }
        }

        /// <summary>
        /// Register <paramref name="info"/>. <paramref name="handler"/> runs on
        /// the game thread inside Commands' guard: it must not block. Do slow
        /// work on your own thread and finish the context from there. An
        /// exception out of the handler fails the command
        /// (<c>handler-exception</c>). Dispose the result to unregister.
        /// </summary>
        /// <exception cref="ArgumentException">The names or texts break the rules on <see cref="CommandInfo"/>, or the wire name is already registered.</exception>
        public static IDisposable Register(CommandInfo info, Action<CommandContext> handler)
        {
            if (info == null)
            {
                throw new ArgumentNullException("info");
            }

            if (handler == null)
            {
                throw new ArgumentNullException("handler");
            }

            var problem = Validate(info);
            if (problem != null)
            {
                throw new ArgumentException(problem, "info");
            }

            var wireName = info.WireName;
            Action<IDictionary<string, object>, Action<IDictionary<string, object>>> slot =
                delegate(IDictionary<string, object> request, Action<IDictionary<string, object>> callback)
                {
                    var context = new CommandContext(request, callback);
                    try
                    {
                        handler(context);
                    }
                    catch (Exception error)
                    {
                        context.Fail("The command failed.", "handler-exception:" + error.GetType().Name);
                    }
                };
            var definition = new Dictionary<string, object>();
            definition["schema"] = SdkWire.CommandSchema;
            definition["wireName"] = wireName;
            definition["plugin"] = info.Plugin;
            definition["name"] = info.Name;
            definition["level"] = info.MinimumRank.ToString().ToLowerInvariant();
            definition["usage"] = info.Usage.Length > 0 ? info.Usage : "!" + info.Plugin + " " + info.Name;
            definition["summary"] = info.Summary;
            definition["cooldownSeconds"] = info.CooldownSeconds;
            definition["owner"] = handler.Method.DeclaringType != null ? handler.Method.DeclaringType.Assembly.GetName().Name : string.Empty;
            definition["confirm"] = info.Confirm;
            if (info.Args != null && info.Args.Count > 0)
            {
                // Plain values only, so no SDK type crosses into Commands.
                var args = new List<IDictionary<string, object>>();
                foreach (var arg in info.Args)
                {
                    if (arg == null)
                    {
                        continue;
                    }

                    var entry = new Dictionary<string, object>();
                    entry["name"] = arg.Name ?? string.Empty;
                    entry["kind"] = arg.Kind ?? string.Empty;
                    entry["label"] = arg.Label ?? string.Empty;
                    entry["required"] = arg.Required;
                    if (arg.Min.HasValue)
                    {
                        entry["min"] = arg.Min.Value;
                    }

                    if (arg.Max.HasValue)
                    {
                        entry["max"] = arg.Max.Value;
                    }

                    if (arg.MaxChars > 0)
                    {
                        entry["maxChars"] = arg.MaxChars;
                    }

                    if (arg.Choices != null)
                    {
                        entry["choices"] = new List<string>(arg.Choices);
                    }

                    args.Add(entry);
                }

                definition["args"] = args;
            }

            var list = SdkWire.SharedList<IDictionary<string, object>>(SdkWire.CommandsSlot);
            lock (list)
            {
                foreach (var existing in list)
                {
                    if (SdkWire.Text(existing, "wireName") == wireName)
                    {
                        throw new ArgumentException("!" + info.Plugin + " " + info.Name + " is already registered.", "info");
                    }
                }

                if (list.Count >= SdkWire.MaxCommandsPerHost)
                {
                    throw new ArgumentException("At most " + SdkWire.MaxCommandsPerHost + " SDK commands per server.", "info");
                }

                AppDomain.CurrentDomain.SetData(SdkWire.HandlerSlotPrefix + wireName, slot);
                list.Add(definition);
            }

            return new Registration(definition, slot, wireName);
        }

        /// <summary>Null when valid, else the reason.</summary>
        public static string Validate(CommandInfo info)
        {
            if (!SdkWire.ValidWord(info.Plugin) || SdkWire.ReservedPlugin(info.Plugin))
            {
                return "Plugin must match [a-z][a-z0-9-]{0,23} and not be a built-in command word.";
            }

            if (!SdkWire.ValidWord(info.Name))
            {
                return "Name must match [a-z][a-z0-9-]{0,23}.";
            }

            if (info.Usage == null || info.Usage.Length > SdkWire.MaxUsageChars || HasControl(info.Usage) ||
                info.Summary == null || info.Summary.Length > SdkWire.MaxSummaryChars || HasControl(info.Summary))
            {
                return "Usage (128) or summary (256) is too long or has control characters.";
            }

            if (info.CooldownSeconds < 0 || info.CooldownSeconds > SdkWire.MaxCooldownSeconds)
            {
                return "CooldownSeconds must be 0 to 3600.";
            }

            if (info.MinimumRank < HeimdallRank.Player || info.MinimumRank > HeimdallRank.Admin)
            {
                return "MinimumRank must be Player, Moderator or Admin.";
            }

            return null;
        }

        private static bool HasControl(string text)
        {
            foreach (var c in text)
            {
                if (char.IsControl(c))
                {
                    return true;
                }
            }

            return false;
        }

        private sealed class Registration : IDisposable
        {
            private readonly IDictionary<string, object> _definition;
            private readonly object _slot;
            private readonly string _wireName;
            private int _disposed;

            public Registration(IDictionary<string, object> definition, object slot, string wireName)
            {
                _definition = definition;
                _slot = slot;
                _wireName = wireName;
            }

            public void Dispose()
            {
                if (Interlocked.Exchange(ref _disposed, 1) != 0)
                {
                    return;
                }

                var list = SdkWire.SharedList<IDictionary<string, object>>(SdkWire.CommandsSlot);
                lock (list)
                {
                    list.Remove(_definition);
                    var domain = AppDomain.CurrentDomain;
                    if (ReferenceEquals(domain.GetData(SdkWire.HandlerSlotPrefix + _wireName), _slot))
                    {
                        domain.SetData(SdkWire.HandlerSlotPrefix + _wireName, null);
                    }
                }
            }
        }
    }
}
