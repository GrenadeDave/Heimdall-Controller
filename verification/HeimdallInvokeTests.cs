using System;
using System.Collections.Generic;
using System.Web.Script.Serialization;
using Heimdall.Native.Commands;

/// <summary>
/// Offline proof for the SDK invoke slot (L7 request, COMMANDS.md section 16):
/// InvokeBroker's statuses, exactly-once delivery, limits, and the
/// operator's per-command cooldown override, which applies to chat and the
/// panel through the one Cooldowns instance. Registered in HeimdallCommandsTests.cs.
/// </summary>
internal static partial class CommandsTests
{
    private sealed class Answers
    {
        public readonly List<IDictionary<string, object>> All = new List<IDictionary<string, object>>();

        public Action<IDictionary<string, object>> Callback
        {
            get { return delegate(IDictionary<string, object> result) { All.Add(result); }; }
        }

        public string Status(int index)
        {
            return index < All.Count ? (string)All[index]["status"] : "<none>";
        }
    }

    private static Dictionary<string, object> InvokeRequest(string steam, string command, string[] args, Action<IDictionary<string, object>> callback)
    {
        var request = new Dictionary<string, object>();
        request["actorSteamId"] = steam;
        request["command"] = command;
        request["arguments"] = args;
        request["origin"] = "panel";
        request["callback"] = callback;
        return request;
    }

    private static void InvokeRules()
    {
        const string a = "76561198000000701";
        var broker = new InvokeBroker { KnownCommand = name => name.StartsWith("ext.panel.", StringComparison.Ordinal) || name.StartsWith("kits.", StringComparison.Ordinal) };

        // ok: queued, taken by the tick, held under its request ID, one terminal answer.
        var ok = new Answers();
        Check("invoke-offer-taken", broker.Offer(InvokeRequest(a, "ext.panel.grids", new string[0], ok.Callback), 0) && ok.All.Count == 0 && broker.Queued == 1);
        InvokeRequest taken;
        Check("invoke-take", broker.TryTake(out taken) && taken.SteamId == 76561198000000701UL && taken.Origin == "panel" && taken.Command == "ext.panel.grids");
        broker.Hold("0123456789abcdef0123456789abcdef", taken);
        broker.Mark("0123456789abcdef0123456789abcdef", "ok", "grids=2", "player");
        Check("invoke-deliver-ok", broker.Deliver("0123456789abcdef0123456789abcdef", "Your grids (2)") && ok.All.Count == 1 && ok.Status(0) == "ok"
            && (string)ok.All[0]["requestId"] == "0123456789abcdef0123456789abcdef" && (string)ok.All[0]["rank"] == "player" && (string)ok.All[0]["text"] == "Your grids (2)");
        Check("invoke-exactly-once", !broker.Deliver("0123456789abcdef0123456789abcdef", "again") && ok.All.Count == 1 && broker.Open == 0);
        Check("invoke-chat-reply-not-taken", !broker.Deliver("ffffffffffffffffffffffffffffffff", "a chat reply"));

        // L5-21 (L7-13 live): Execute's "failed" placeholder is replaced before the first reply
        // for commands the Controller commits (mute, ban, rank change) and ones that only start.
        var committed = RunPlaceholder(broker, a, "11111111111111111111111111111111", delegate(string id) { broker.MarkCommitted(id, true); });
        Check("invoke-committed-ok", committed.All.Count == 1 && committed.Status(0) == "ok" && (string)committed.All[0]["reason"] == string.Empty
            && (string)committed.All[0]["rank"] == "moderator", committed.All.Count == 1 ? committed.Status(0) : "none");
        var uncommitted = RunPlaceholder(broker, a, "22222222222222222222222222222222", delegate(string id) { broker.MarkCommitted(id, false); });
        Check("invoke-uncommitted-failed", uncommitted.Status(0) == "failed" && (string)uncommitted.All[0]["reason"] == "not-committed");
        var started = RunPlaceholder(broker, a, "33333333333333333333333333333333", delegate(string id) { broker.MarkStarted(id, true, "archiving"); });
        Check("invoke-started-ok", started.Status(0) == "ok" && (string)started.All[0]["reason"] == "archiving");
        var notStarted = RunPlaceholder(broker, a, "44444444444444444444444444444444", delegate(string id) { broker.MarkStarted(id, false, "save-in-progress"); });
        Check("invoke-not-started-failed", notStarted.Status(0) == "failed" && (string)notStarted.All[0]["reason"] == "save-in-progress");
        var placeholder = RunPlaceholder(broker, a, "55555555555555555555555555555555", null);
        Check("invoke-placeholder-still-failed", placeholder.Status(0) == "failed");

        // A default status of a held run is failed (a handler that failed, a timeout).
        var failed = RunHeld(broker, a, "11111111111111111111111111111111", null);
        Check("invoke-failed", failed.Status(0) == "failed");
        // denied and unavailable carry the reason and rank.
        var denied = RunHeld(broker, a, "22222222222222222222222222222222", new[] { "denied", "disabled-by-operator", "player" });
        Check("invoke-denied", denied.Status(0) == "denied" && (string)denied.All[0]["reason"] == "disabled-by-operator" && (string)denied.All[0]["rank"] == "player");
        var unavailable = RunHeld(broker, a, "33333333333333333333333333333333", new[] { "unavailable", "controller-unreachable", "" });
        Check("invoke-unavailable", unavailable.Status(0) == "unavailable" && (string)unavailable.All[0]["reason"] == "controller-unreachable");

        // cooldown and refused: before the Controller, no request ID.
        var cooled = new Answers();
        broker.Offer(InvokeRequest(a, "ext.panel.profile", new[] { "7" }, cooled.Callback), 0);
        broker.TryTake(out taken);
        broker.Refuse(taken, "cooldown", "!panel profile is on cooldown for 95 s.", "cooldown", 95);
        Check("invoke-cooldown", cooled.All.Count == 1 && cooled.Status(0) == "cooldown" && (string)cooled.All[0]["cooldownSeconds"] == "95" && (string)cooled.All[0]["requestId"] == "");
        broker.Refuse(taken, "refused", "late", "x", 0);
        Check("invoke-refuse-after-finish-ignored", cooled.All.Count == 1);

        var builtin = new Answers();
        Check("invoke-builtin-refused", broker.Offer(InvokeRequest(a, "kick", new[] { "x" }, builtin.Callback), 0) && builtin.Status(0) == "refused" && broker.Queued == 0);
        Check("invoke-allowlist", InvokeBroker.Invokable("kits.list") && InvokeBroker.Invokable("kits.claim") && InvokeBroker.Invokable("ext.panel.grids")
            && !InvokeBroker.Invokable("kick") && !InvokeBroker.Invokable("kits") && !InvokeBroker.Invokable("ext.") && !InvokeBroker.Invokable(null));
        var kit = new Answers();
        Check("invoke-kit-builtin-taken", broker.Offer(InvokeRequest("76561198000000703", "kits.claim", new[] { "starter", "4" }, kit.Callback), 0) && kit.All.Count == 0);
        Check("invoke-kit-chat-text", InvokeBroker.ChatText("kits.claim", new[] { "starter", "4" }) == "!kits claim \"starter\" \"4\"", InvokeBroker.ChatText("kits.claim", new[] { "starter", "4" }));
        broker.Clear();

        // L7-03's panel pages: motd, backup.list and backup.restore (re-opened after L2-13), only in the panel's forms.
        Check("invoke-panel-builtins-allowed", InvokeBroker.Invokable("motd") && InvokeBroker.Invokable("backup.list") && InvokeBroker.Invokable("backup.restore")
            && !InvokeBroker.Invokable("backup") && !InvokeBroker.Invokable("grids.delete") && InvokeBroker.AllowedBuiltins.Length == InvokeBroker.BuiltinMaxArguments.Length);
        var forms = new InvokeBroker();
        var formOk = new Answers();
        Check("invoke-motd-taken", forms.Offer(InvokeRequest("76561198000000711", "motd", new string[0], formOk.Callback), 0) && formOk.All.Count == 0);
        Check("invoke-backup-list-taken", forms.Offer(InvokeRequest("76561198000000712", "backup.list", null, formOk.Callback), 0) && formOk.All.Count == 0);
        Check("invoke-backup-restore-taken", forms.Offer(InvokeRequest("76561198000000713", "backup.restore", new[] { "a1b2c3" }, formOk.Callback), 0) && formOk.All.Count == 0 && forms.Queued == 3);
        var formBad = new Answers();
        forms.Offer(InvokeRequest("76561198000000714", "backup.list", new[] { "Bo" }, formBad.Callback), 0);
        forms.Offer(InvokeRequest("76561198000000715", "backup.restore", new[] { "a1b2c3", "here" }, formBad.Callback), 0);
        forms.Offer(InvokeRequest("76561198000000716", "motd", new[] { "x" }, formBad.Callback), 0);
        forms.Offer(InvokeRequest("76561198000000717", "kits.claim", new[] { "starter", "4", "x" }, formBad.Callback), 0);
        Check("invoke-other-forms-refused", formBad.All.Count == 4 && forms.Queued == 3 && formBad.Status(0) == "refused" && formBad.Status(3) == "refused"
            && (string)formBad.All[0]["reason"] == "invoke-form" && (string)formBad.All[1]["reason"] == "invoke-form" && (string)formBad.All[3]["reason"] == "invoke-form");
        Check("invoke-ext-no-form-limit", InvokeBroker.MaxArguments("ext.panel.ping") == -1 && InvokeBroker.MaxArguments("kits.claim") == 2 && InvokeBroker.MaxArguments("backup.restore") == 1);
        ParsedCommand restore;
        string restoreError;
        var restoreText = InvokeBroker.ChatText("backup.restore", new[] { "a1b2c3" });
        Check("invoke-backup-restore-chat-text", CommandParser.TryParse(restoreText, out restore, out restoreError)
            && restore.Name == "backup.restore" && restore.Args.Length == 1 && restore.Args[0] == "a1b2c3", restoreText + " " + restoreError);
        ParsedCommand list;
        Check("invoke-backup-list-chat-text", CommandParser.TryParse(InvokeBroker.ChatText("backup.list", new string[0]), out list, out restoreError)
            && list.Name == "backup.list" && list.Args.Length == 0, restoreError);
        var known = new InvokeBroker { KnownCommand = name => name == "motd" || name == "backup.list" || name == "backup.restore" };
        Check("invoke-accepts", known.Accepts("motd") && known.Accepts("backup.list") && known.Accepts("backup.restore") && !known.Accepts("kits.list")
            && !known.Accepts(null) && !new InvokeBroker { KnownCommand = delegate { throw new InvalidOperationException(); } }.Accepts("motd"));
        forms.Clear();

        var unknown = new Answers();
        Check("invoke-unknown-extension-refused", broker.Offer(InvokeRequest(a, "ext.other.thing", new string[0], unknown.Callback), 0) && unknown.Status(0) == "refused");
        var noActor = new Answers();
        Check("invoke-no-actor-refused", broker.Offer(InvokeRequest("0", "ext.panel.grids", new string[0], noActor.Callback), 0) && noActor.Status(0) == "refused");
        var quote = new Answers();
        Check("invoke-quote-argument-refused", broker.Offer(InvokeRequest(a, "ext.panel.ping", new[] { "1\" \"2" }, quote.Callback), 0) && quote.Status(0) == "refused");
        Check("invoke-no-callback-not-taken", !broker.Offer(InvokeRequest(a, "ext.panel.grids", new string[0], null), 0));

        // busy: one request per actor; another actor is unaffected.
        var first = new Answers();
        var second = new Answers();
        var other = new Answers();
        broker.Offer(InvokeRequest(a, "ext.panel.grids", new string[0], first.Callback), 0);
        Check("invoke-busy-same-actor", broker.Offer(InvokeRequest(a, "ext.panel.ping", new[] { "1" }, second.Callback), 0) && second.Status(0) == "busy" && first.All.Count == 0);
        Check("invoke-other-actor-queued", broker.Offer(InvokeRequest("76561198000000702", "ext.panel.grids", new string[0], other.Callback), 0) && other.All.Count == 0 && broker.Queued == 2);
        broker.Clear();

        // Full: 64 open requests, then false (the caller answers busy itself).
        var full = new InvokeBroker();
        var sink = new Answers();
        for (var i = 0; i < InvokeBroker.MaxQueued; i++)
        {
            full.Offer(InvokeRequest((76561198000001000UL + (ulong)i).ToString(), "ext.panel.grids", new string[0], sink.Callback), 0);
        }

        Check("invoke-full-returns-false", full.Open == InvokeBroker.MaxQueued && !full.Offer(InvokeRequest("76561198000009999", "ext.panel.grids", new string[0], sink.Callback), 0) && sink.All.Count == 0);

        // Deadline: an open request is finished "failed", and the actor is free again.
        Check("invoke-sweep-deadline", full.Sweep(InvokeBroker.DeadlineMs + 1) == InvokeBroker.MaxQueued && sink.All.Count == InvokeBroker.MaxQueued
            && sink.Status(0) == "failed" && (string)sink.All[0]["reason"] == "invoke-deadline" && full.Open == 0);

        // A throwing callback is caught and reported, once.
        var errors = new List<string>();
        var throwing = new InvokeBroker { OnError = delegate(string command, string kind) { errors.Add(command + ":" + kind); } };
        Check("invoke-callback-throws-caught", throwing.Offer(InvokeRequest("0", "ext.panel.grids", new string[0], delegate { throw new InvalidOperationException(); }), 0)
            && errors.Count == 1 && errors[0] == "ext.panel.grids:InvalidOperationException");

        // Every status the slot documents is one the broker can send.
        Check("invoke-statuses", string.Join(",", InvokeBroker.Statuses) == "ok,failed,denied,unavailable,cooldown,busy,refused");

        // The chat text round-trips through chat's own parser and its limits.
        var text = InvokeBroker.ChatText("ext.panel.ping", new[] { "123456789", "two words" });
        var spec = new CommandSpec("ext.panel.ping", "!panel ping <gridId>", "", 0, 16, 10);
        ParsedCommand parsed;
        string error;
        var parsedOk = CommandParser.TryParse(text, name => name == "ext.panel.ping" ? spec : null, out parsed, out error);
        Check("invoke-chat-text-roundtrip", text == "!panel ping \"123456789\" \"two words\"" && parsedOk && parsed.Name == "ext.panel.ping"
            && parsed.Args.Length == 2 && parsed.Args[1] == "two words", text + " " + error);
        var tooMany = new string[17];
        for (var i = 0; i < tooMany.Length; i++) tooMany[i] = "x";
        Check("invoke-chat-limits-apply", !CommandParser.TryParse(InvokeBroker.ChatText("ext.panel.ping", tooMany), name => spec, out parsed, out error)
            && !CommandParser.TryParse(InvokeBroker.ChatText("ext.panel.ping", new[] { new string('a', 257) }), name => spec, out parsed, out error));

        // The operator's cooldown override replaces the registered one, for every caller of the shared Cooldowns.
        var json = new JavaScriptSerializer().Deserialize<Dictionary<string, object>>(
            "{\"extensions\":{\"cooldownSeconds\":{\"ext.panel.profile\":300,\"ext.panel.ping\":0,\"ext.bad\":4000,\"grids.list\":5}}}");
        var settings = CommandSettings.Parse(json);
        Check("cooldown-override-parsed", settings.ExtensionCooldown("ext.panel.profile") == 300 && settings.ExtensionCooldown("ext.panel.ping") == 0
            && settings.ExtensionCooldown("ext.bad") == -1 && settings.ExtensionCooldown("grids.list") == -1 && settings.ExtensionCooldown("ext.panel.grids") == -1);
        var cooldowns = new Cooldowns { Override = settings.ExtensionCooldown };
        var profile = new CommandSpec("ext.panel.profile", "", "", 1, 1, 120);
        var ping = new CommandSpec("ext.panel.ping", "", "", 1, 1, 10);
        var grids = new CommandSpec("ext.panel.grids", "", "", 0, 0, 3);
        cooldowns.Start(a, profile, 0);
        cooldowns.Start(a, ping, 0);
        cooldowns.Start(a, grids, 0);
        Check("cooldown-override-replaces-registered", cooldowns.Remaining(a, profile, 200000) == 100 && cooldowns.Remaining(a, profile, 300001) == 0);
        Check("cooldown-override-zero-disables", cooldowns.Remaining(a, ping, 1) == 0);
        Check("cooldown-no-override-keeps-registered", cooldowns.Remaining(a, grids, 1000) == 2 && new Cooldowns().Seconds(profile) == 120);
    }

    /// <summary>As Execute does: hold, the "failed" placeholder with the rank, the real mark (if any), deliver.</summary>
    private static Answers RunPlaceholder(InvokeBroker broker, string steam, string requestId, Action<string> mark)
    {
        var answers = new Answers();
        broker.Offer(InvokeRequest(steam, "ext.panel.ping", new[] { "1" }, answers.Callback), 0);
        InvokeRequest taken;
        broker.TryTake(out taken);
        broker.Hold(requestId, taken);
        broker.Mark(requestId, "failed", string.Empty, "moderator");
        if (mark != null)
        {
            mark(requestId);
        }

        broker.Deliver(requestId, "Muted 76561198000000712 on every server.");
        return answers;
    }

    /// <summary>Offer, take, hold, optionally mark (status, reason, rank), deliver.</summary>
    private static Answers RunHeld(InvokeBroker broker, string steam, string requestId, string[] mark)
    {
        var answers = new Answers();
        broker.Offer(InvokeRequest(steam, "ext.panel.ping", new[] { "1" }, answers.Callback), 0);
        InvokeRequest taken;
        broker.TryTake(out taken);
        broker.Hold(requestId, taken);
        if (mark != null)
        {
            broker.Mark(requestId, mark[0], mark[1], mark[2]);
        }

        broker.Deliver(requestId, "text");
        return answers;
    }
}
