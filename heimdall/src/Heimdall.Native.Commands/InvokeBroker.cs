using System;
using System.Collections.Generic;
using System.Globalization;

namespace Heimdall.Native.Commands
{
    /// <summary>
    /// L7 (SDK invoke, COMMANDS.md section 16): the bookkeeping for running an
    /// SDK command for a player without a chat reply. Engine-free, so the
    /// offline suite tests it; game thread only (no locks).
    ///
    /// <list type="bullet">
    /// <item>Its own queue of at most <see cref="MaxQueued"/> requests, queued
    /// plus running, apart from chat's inbox, so panel traffic cannot starve chat.</item>
    /// <item>One request per actor at a time: a second one is answered "busy" at once.</item>
    /// <item>Exactly one terminal callback per request. A callback that throws is
    /// caught and reported; it never reaches the tick.</item>
    /// <item>A request still open after <see cref="DeadlineMs"/> (an SDK handler
    /// has 300 s) is finished "failed", so an actor is never stuck.</item>
    /// </list>
    /// The actor's Steam ID is whatever the caller passes. Commands trusts it as
    /// it trusts chat's author: the caller (Heimdall.Native.Panel) takes it from
    /// the network sender of the secure message, never from the payload.
    /// </summary>
    public sealed class InvokeBroker
    {
        public const int MaxQueued = 64;
        public const long DeadlineMs = 330000;
        public const string StatusOk = "ok";

        public static readonly string[] Statuses = { "ok", "failed", "denied", "unavailable", "cooldown", "busy", "refused" };

        /// <summary>
        /// The built-ins invoke may run (COMMANDS.md section 16): L5's kit commands (section 17) and,
        /// for L7's panel pages, <c>motd</c>, <c>backup.list</c> and <c>backup.restore</c>. Every other
        /// built-in is refused. <c>backup.restore</c> was held until L2-13's lineage slot (which closes the
        /// fix-then-restore duplicate) was merged and proven live; the coordinator re-opened it on 30 Nov.
        /// </summary>
        public static readonly string[] AllowedBuiltins = { "kits.list", "kits.claim", "motd", "backup.list", "backup.restore" };

        /// <summary>
        /// The most arguments each allowed built-in takes through invoke, in the same order as
        /// <see cref="AllowedBuiltins"/>. Narrower than chat on purpose: <c>backup.list</c> takes
        /// no player (always the actor's own list) and <c>backup.restore</c> takes only the archive ID
        /// (never <c>here</c>). Chat's own minimums still apply after this.
        /// </summary>
        public static readonly int[] BuiltinMaxArguments = { 0, 2, 0, 0, 1 };

        /// <summary>The most arguments <paramref name="command"/> may carry through invoke; -1 for no limit here (<c>ext.*</c>).</summary>
        public static int MaxArguments(string command)
        {
            var index = command == null ? -1 : Array.IndexOf(AllowedBuiltins, command);
            return index < 0 ? -1 : BuiltinMaxArguments[index];
        }

        /// <summary><c>ext.*</c>, or one of <see cref="AllowedBuiltins"/>.</summary>
        public static bool Invokable(string command)
        {
            return command != null && ((command.StartsWith("ext.", StringComparison.Ordinal) && command.Length >= 7)
                || Array.IndexOf(AllowedBuiltins, command) >= 0);
        }

        /// <summary>Would <see cref="Offer"/> take this name past the name checks? Never throws.</summary>
        public bool Accepts(string command)
        {
            try
            {
                return Invokable(command) && (KnownCommand == null || KnownCommand(command));
            }
            catch (Exception)
            {
                return false;
            }
        }

        private readonly Queue<InvokeRequest> _queue = new Queue<InvokeRequest>();
        private readonly Dictionary<ulong, InvokeRequest> _byActor = new Dictionary<ulong, InvokeRequest>();
        private readonly Dictionary<string, InvokeRequest> _held = new Dictionary<string, InvokeRequest>(StringComparer.Ordinal);

        /// <summary>Called with a short reason when a callback throws.</summary>
        public Action<string, string> OnError;

        /// <summary>Accepts an <c>ext.*</c> name the host knows; null means any well-formed one.</summary>
        public Func<string, bool> KnownCommand;

        public int Open
        {
            get { return _byActor.Count; }
        }

        public int Queued
        {
            get { return _queue.Count; }
        }

        /// <summary>
        /// False only when full or not taking requests (the caller should answer
        /// "busy"). Every other request is taken and gets exactly one callback,
        /// at once for a refusal or a busy actor, later for a run.
        /// </summary>
        public bool Offer(IDictionary<string, object> data, long nowMs)
        {
            return Offer(data, nowMs, false);
        }

        /// <summary>
        /// L5-19 (COMMANDS.md section 24.4): a staff run from Commands' own staff slot,
        /// already checked against <see cref="StaffForms"/>. It may run the built-ins in
        /// the staff table, its origin is always <c>panel-staff</c>, and it may carry a
        /// <c>targetSubject</c> for an <c>ext.*</c> command. The public invoke slot can't
        /// reach this: an origin of <c>panel-staff</c> there becomes <c>sdk</c>.
        /// </summary>
        public bool OfferStaff(IDictionary<string, object> data, long nowMs)
        {
            return Offer(data, nowMs, true);
        }

        private bool Offer(IDictionary<string, object> data, long nowMs, bool staff)
        {
            if (data == null)
            {
                return false;
            }

            object value;
            var callback = data.TryGetValue("callback", out value) ? value as Action<IDictionary<string, object>> : null;
            if (callback == null)
            {
                // Nobody to answer: not taken.
                return false;
            }

            if (_byActor.Count >= MaxQueued)
            {
                return false;
            }

            var request = new InvokeRequest
            {
                Callback = callback,
                Command = data.TryGetValue("command", out value) ? value as string : null,
                Arguments = data.TryGetValue("arguments", out value) ? value as string[] : null,
                Origin = staff ? StaffForms.Origin : (data.TryGetValue("origin", out value) ? value as string : null),
                TargetSubject = staff && data.TryGetValue("targetSubject", out value) ? value as string : null,
                OfferedMs = nowMs
            };
            ulong steamId;
            var steamText = data.TryGetValue("actorSteamId", out value) ? value as string : null;
            if (!ulong.TryParse(steamText, NumberStyles.None, CultureInfo.InvariantCulture, out steamId) || steamId == 0)
            {
                Finish(request, "refused", "The request has no player.", "bad-actor", 0);
                return true;
            }

            request.SteamId = steamId;
            var allowed = staff
                ? request.Command != null && (StaffForms.Builtin(request.Command) != null || (request.Command.StartsWith("ext.", StringComparison.Ordinal) && request.Command.Length >= 7))
                : Invokable(request.Command);
            if (!allowed || (KnownCommand != null && !KnownCommand(request.Command)))
            {
                Finish(request, "refused", "Only plugin commands and the panel's built-in commands can be run this way.", "not-invokable", 0);
                return true;
            }

            if (request.Arguments == null)
            {
                request.Arguments = new string[0];
            }

            var most = staff ? -1 : MaxArguments(request.Command);
            if (most >= 0 && request.Arguments.Length > most)
            {
                Finish(request, "refused", "That form of the command can't be run this way.", "invoke-form", 0);
                return true;
            }

            foreach (var argument in request.Arguments)
            {
                // Quotes and backslashes would change how chat's parser splits the words.
                if (argument == null || argument.IndexOf('"') >= 0 || argument.IndexOf('\\') >= 0)
                {
                    Finish(request, "refused", "An argument holds a quote or a backslash.", "bad-argument", 0);
                    return true;
                }
            }

            if (request.TargetSubject != null && !CommandParser.IsSteamId(request.TargetSubject))
            {
                Finish(request, "refused", "The request names no player.", "bad-target", 0);
                return true;
            }

            if (!ValidOrigin(request.Origin) || (!staff && request.Origin == StaffForms.Origin))
            {
                request.Origin = "sdk";
            }

            if (_byActor.ContainsKey(steamId))
            {
                Finish(request, "busy", "Still working on your last request.", "actor-busy", 0);
                return true;
            }

            _byActor[steamId] = request;
            _queue.Enqueue(request);
            return true;
        }

        public bool TryTake(out InvokeRequest request)
        {
            if (_queue.Count > 0)
            {
                request = _queue.Dequeue();
                return true;
            }

            request = null;
            return false;
        }

        /// <summary>The run has a request ID; its reply will come through <see cref="Deliver"/>.</summary>
        public void Hold(string requestId, InvokeRequest request)
        {
            if (request == null || request.Completed || string.IsNullOrEmpty(requestId))
            {
                return;
            }

            request.RequestId = requestId;
            _held[requestId] = request;
        }

        /// <summary>How the run ended, set just before its reply text is sent.</summary>
        public void Mark(string requestId, string status, string reason, string rank)
        {
            InvokeRequest request;
            if (!string.IsNullOrEmpty(requestId) && _held.TryGetValue(requestId, out request))
            {
                request.Status = status;
                request.Reason = reason ?? string.Empty;
                if (rank != null)
                {
                    request.Rank = rank;
                }
            }
        }

        /// <summary>True when the reply belonged to an invoked run; it is that run's one terminal answer.</summary>
        /// <summary>
        /// L5-21 (L7-13 live): a command the Controller commits itself (ban, mute, rank
        /// change) answers ok when committed, failed / not-committed when not.
        /// </summary>
        public void MarkCommitted(string requestId, bool committed)
        {
            Mark(requestId, committed ? "ok" : "failed", committed ? string.Empty : "not-committed", null);
        }

        /// <summary>
        /// L5-21: a command whose first reply only says it started (a save, an archive before
        /// a delete) answers ok with that step as the reason; not started is failed with why.
        /// </summary>
        public void MarkStarted(string requestId, bool started, string detail)
        {
            Mark(requestId, started ? "ok" : "failed", detail ?? string.Empty, null);
        }

        public bool Deliver(string requestId, string text)
        {
            InvokeRequest request;
            if (string.IsNullOrEmpty(requestId) || !_held.TryGetValue(requestId, out request))
            {
                return false;
            }

            Finish(request, request.Status, text, request.Reason, 0);
            return true;
        }

        /// <summary>Finish a request that never reached the Controller (parse, cooldown, resolve).</summary>
        public void Refuse(InvokeRequest request, string status, string text, string reason, int cooldownSeconds)
        {
            Finish(request, status, text, reason, cooldownSeconds);
        }

        /// <summary>Finish requests left open past the deadline. Returns how many.</summary>
        public int Sweep(long nowMs)
        {
            var late = new List<InvokeRequest>();
            foreach (var request in _byActor.Values)
            {
                if (nowMs - request.OfferedMs > DeadlineMs)
                {
                    late.Add(request);
                }
            }

            foreach (var request in late)
            {
                Finish(request, "failed", "No answer in time.", "invoke-deadline", 0);
            }

            return late.Count;
        }

        /// <summary>The host is unloading: forget everything, call nobody.</summary>
        public void Clear()
        {
            _queue.Clear();
            _byActor.Clear();
            _held.Clear();
        }

        private void Finish(InvokeRequest request, string status, string text, string reason, int cooldownSeconds)
        {
            if (request == null || request.Completed)
            {
                return;
            }

            request.Completed = true;
            InvokeRequest current;
            if (request.SteamId != 0 && _byActor.TryGetValue(request.SteamId, out current) && ReferenceEquals(current, request))
            {
                _byActor.Remove(request.SteamId);
            }

            if (request.RequestId != null)
            {
                _held.Remove(request.RequestId);
            }

            var result = new Dictionary<string, object>();
            result["requestId"] = request.RequestId ?? string.Empty;
            result["status"] = Array.IndexOf(Statuses, status) >= 0 ? status : "failed";
            result["text"] = text ?? string.Empty;
            result["reason"] = reason ?? string.Empty;
            result["rank"] = request.Rank ?? string.Empty;
            result["cooldownSeconds"] = cooldownSeconds > 0 ? cooldownSeconds.ToString(CultureInfo.InvariantCulture) : string.Empty;
            try
            {
                request.Callback(result);
            }
            catch (Exception error)
            {
                if (OnError != null)
                {
                    OnError(request.Command ?? string.Empty, error.GetType().Name);
                }
            }
        }

        private static bool ValidOrigin(string origin)
        {
            if (string.IsNullOrEmpty(origin) || origin.Length > 16 || origin[0] < 'a' || origin[0] > 'z')
            {
                return false;
            }

            foreach (var c in origin)
            {
                if (!((c >= 'a' && c <= 'z') || (c >= '0' && c <= '9') || c == '-'))
                {
                    return false;
                }
            }

            return true;
        }

        /// <summary>
        /// The chat text that runs <paramref name="wireName"/> with these arguments: <c>ext.panel.ping</c> + ["7"]
        /// is <c>!panel ping "7"</c>. Arguments never hold a quote or a backslash (<see cref="Offer"/> refuses them),
        /// so chat's parser gives back exactly these words and applies its own limits (16 arguments, 256 characters).
        /// </summary>
        public static string ChatText(string wireName, string[] arguments)
        {
            var words = wireName.StartsWith("ext.", StringComparison.Ordinal) ? wireName.Substring(4) : wireName;
            var text = new System.Text.StringBuilder("!").Append(words.Replace('.', ' '));
            foreach (var argument in arguments ?? new string[0])
            {
                text.Append(" \"").Append(argument ?? string.Empty).Append('"');
            }

            return text.ToString();
        }
    }

    /// <summary>One invoked run.</summary>
    public sealed class InvokeRequest
    {
        public ulong SteamId;
        public string Command;
        public string[] Arguments;
        public string Origin;
        /// <summary>L5-19: a staff run's <c>ext.*</c> target, sent as the authorize <c>targetSubject</c>.</summary>
        public string TargetSubject;
        public Action<IDictionary<string, object>> Callback;
        public long OfferedMs;
        public string RequestId;
        public string Status = "failed";
        public string Reason = string.Empty;
        public string Rank = string.Empty;
        public bool Completed;

        public bool Held
        {
            get { return RequestId != null; }
        }
    }
}
