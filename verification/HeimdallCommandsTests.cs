using System;
using System.Collections.Generic;
using System.Globalization;
using System.IO;
using System.Net;
using System.Text;
using System.Threading;
using System.Web.Script.Serialization;
using Heimdall.Native.Commands;
using Heimdall.Native.Destination;
using Heimdall.Native.Shared.Engine;

/// <summary>
/// Offline proof for L5 slice A (Heimdall.Native.Commands). It compiles the
/// shipped engine-free sources (CommandLine, CommandWorker and the linked L1
/// bridge client) and checks:
///  - chat parsing, argument shape, Steam IDs, coordinates, cooldowns;
///  - the worker against a scripted transport: authorize allowed / denied /
///    refused / unreachable (fail closed, same bytes on every retry), ban
///    committed before the tick runs, MOTD, save evidence;
///  - with --controller: the worker against the real Rust Controller binary
///    (enroll, custom rank, allowed and denied commands, audit, ban outcome).
/// </summary>
internal static partial class CommandsTests
{
    private static int _failures;
    private static readonly List<string> Lines = new List<string>();
    private static readonly JavaScriptSerializer Json = new JavaScriptSerializer();

    private static void Check(string name, bool condition, string detail)
    {
        if (!condition)
        {
            _failures++;
        }

        Lines.Add((condition ? "pass " : "fail ") + name + (string.IsNullOrEmpty(detail) ? string.Empty : " detail=" + detail));
    }

    private static void Check(string name, bool condition)
    {
        Check(name, condition, null);
    }

    private static int Main(string[] args)
    {
        var scratch = args.Length > 0 ? args[0] : Path.GetTempPath();
        var summary = args.Length > 1 ? args[1] : null;
        string controller = null;
        string tokenFile = null;
        for (var i = 2; i + 1 < args.Length; i += 2)
        {
            if (args[i] == "--controller")
            {
                controller = args[i + 1];
            }
            else if (args[i] == "--operator-token-file")
            {
                tokenFile = args[i + 1];
            }
        }

        Run("parser", Parser);
        Run("cooldowns", CooldownRules);
        Run("worker-scripted", delegate { WorkerScripted(scratch); });
        Run("save-evidence", delegate { SaveWatchRules(scratch); });
        Run("slice-b-votes", VoteRules);
        Run("slice-b-auto", AutoRules);
        Run("slice-b-settings", SettingsRules);
        Run("slice-b-archive-rule", ArchiveRules);
        Run("slice-b-worker", delegate { WorkerSliceB(scratch); });
        Run("slice-c-sdk", delegate { SdkRules(scratch); });
        Run("slice-d-chat-bus", delegate { ChatBusRules(scratch); });
        Run("slice-e-presence", delegate { PresenceRules(scratch); });
        Run("l7-sdk-invoke", InvokeRules);
        Run("slice-h-respawn", delegate { RespawnRulesTests(scratch); });
        Run("l5-09-kits", delegate { KitRules(scratch); });
        Run("l5-10-pve", delegate { PveRulesChecks(); });
        Run("l5-11-panel-settings", delegate { PanelSettingsChecks(); });
        Run("l5-14-outbox", delegate { OutboxChecks(scratch); });
        Run("l9-01-chat-author", ChatAuthorChecks);
        Run("l5-15-l9-follow-ups", L515Checks);
        Run("l5-16-node-warning", delegate { NodeWarningChecks(scratch); });
        Run("l5-18-welcome", delegate { WelcomeChecks(scratch); });
        Run("l5-19-staff", StaffChecks);
        Run("l5-23-conceal-slot", ConcealSlotChecks);
        if (controller != null)
        {
            Run("worker-controller", delegate { WorkerAgainstController(controller, File.ReadAllText(tokenFile).Trim(), scratch); });
        }
        else
        {
            Lines.Add("skip worker-controller (no --controller)");
        }

        foreach (var line in Lines)
        {
            Console.WriteLine(line);
        }

        Console.WriteLine("commands-tests failures=" + _failures + " checks=" + Lines.Count);
        if (summary != null)
        {
            var data = new Dictionary<string, object>();
            data["schema"] = "heimdall.l5-commands-tests.v1";
            data["claim"] = "offline";
            data["failures"] = _failures;
            data["controller"] = controller ?? string.Empty;
            data["lines"] = Lines;
            File.WriteAllText(summary, Json.Serialize(data), new UTF8Encoding(false));
        }

        return _failures == 0 ? 0 : 1;
    }

    private static void Run(string name, Action test)
    {
        try
        {
            test();
        }
        catch (Exception error)
        {
            Check(name + "-threw", false, error.GetType().Name + ": " + error.Message);
        }
    }

    // ---- parser ------------------------------------------------------------

    private static ParsedCommand Parse(string text)
    {
        ParsedCommand command;
        string error;
        return CommandParser.TryParse(text, out command, out error) ? command : null;
    }

    private static string Error(string text)
    {
        ParsedCommand command;
        string error;
        return CommandParser.TryParse(text, out command, out error) ? null : error;
    }

    private static void Parser()
    {
        Check("is-command", CommandParser.IsCommand("!help") && CommandParser.IsCommand("  !save "));
        Check("not-command", !CommandParser.IsCommand("hello") && !CommandParser.IsCommand("!") &&
                             !CommandParser.IsCommand("! help") && !CommandParser.IsCommand("!!x") &&
                             !CommandParser.IsCommand("/help") && !CommandParser.IsCommand(null));
        var help = Parse("!HELP");
        Check("help", help != null && help.Name == "help" && help.Args.Length == 0);
        var grids = Parse("!grids list Bob");
        Check("grids-list", grids != null && grids.Name == "grids.list" && grids.Args.Length == 1 && grids.Args[0] == "Bob");
        var stop = Parse("!grids stop \"Red Ship\"");
        Check("grids-stop-quoted", stop != null && stop.Name == "grids.stop" && stop.Args[0] == "Red Ship");
        var ban = Parse("!ban \"Bad Guy\" griefing \"the \\\"base\\\"\"");
        Check("ban-quoted-reason", ban != null && ban.Args.Length == 3 && ban.Args[0] == "Bad Guy" && ban.Args[2] == "the \"base\"" &&
                                   ban.Rest(1) == "griefing the \"base\"", ban == null ? null : string.Join("|", ban.Args));
        var say = Parse("!say hello   world");
        Check("say-rest", say != null && say.Rest(0) == "hello world");
        Check("unknown", Error("!fly") == "Unknown command !fly. Try !help.", Error("!fly"));
        Check("grids-needs-sub", Error("!grids") != null && Error("!grids").StartsWith("Usage:"));
        var delete = Parse("!grids delete 123");
        Check("grids-delete", delete != null && delete.Name == "grids.delete" && delete.Args[0] == "123");
        var backup = Parse("!backup restore abc here");
        Check("backup-restore", backup != null && backup.Name == "backup.restore" && backup.Args.Length == 2);
        Check("backup-needs-sub", Error("!backup") != null && Error("!backup").StartsWith("Usage: !backup"));
        var give = Parse("!give Bob Ingot/Iron 50");
        Check("give", give != null && give.Name == "give" && give.Args[1] == "Ingot/Iron");
        Check("give-needs-item", Error("!give Bob") == "Usage: !give <player> <Type/Subtype> [amount]", Error("!give Bob"));
        Check("promote-args", Parse("!promote Bob vip") != null && Error("!promote") != null && Error("!promote a b c") != null);
        Check("vote-one-arg", Parse("!vote restart") != null && Error("!vote") != null);
        Check("internal-not-reachable", Error("!vote.restart") != null && CommandCatalog.Find("vote.restart") == null);
        Check("grids-unknown-sub", Error("!grids eat") == "Unknown command !grids eat. Try !help.", Error("!grids eat"));
        Check("kick-needs-target", Error("!kick") == "Usage: !kick <player> [reason]", Error("!kick"));
        Check("save-no-args", Error("!save now") == "Usage: !save");
        Check("tp-max-args", Error("!tp 1 2 3 4") != null);
        Check("unclosed-quote", Error("!say \"oops") == "Unclosed quote.");
        Check("control-char", Error("!say a\u0007b") == "Control characters are not allowed.");
        Check("too-long", Error("!say " + new string('a', 1100)) == "Command too long.");
        Check("arg-too-long", Error("!say " + new string('a', 300)) == "Argument too long.");
        Check("steam-ids", CommandParser.IsSteamId("76561198000000001") && CommandParser.IsSteamId("18446744073709551615") &&
                           !CommandParser.IsSteamId("18446744073709551616") && !CommandParser.IsSteamId("0") &&
                           !CommandParser.IsSteamId("0765") && !CommandParser.IsSteamId("-5") && !CommandParser.IsSteamId("console"));
        double x, y, z;
        Check("coordinates", CommandParser.TryCoordinates(new[] { "1.5", "-2", "3e3" }, out x, out y, out z) && x == 1.5 && y == -2 && z == 3000);
        Check("coordinates-refused", !CommandParser.TryCoordinates(new[] { "1", "NaN", "3" }, out x, out y, out z) &&
                                     !CommandParser.TryCoordinates(new[] { "1", "2" }, out x, out y, out z) &&
                                     !CommandParser.TryCoordinates(new[] { "1,5", "2", "3" }, out x, out y, out z) &&
                                     !CommandParser.TryCoordinates(new[] { "1e12", "2", "3" }, out x, out y, out z));
        var names = new HashSet<string>();
        foreach (var spec in CommandCatalog.All)
        {
            names.Add(spec.Name);
        }

        // Must equal controller/src/commands.rs CATALOG.
        var expected = new[]
        {
            "help", "motd", "players", "kick", "ban", "unban", "tp", "grids.list", "grids.stop", "grids.delete", "say", "save",
            "give", "promote", "demote", "vote", "backup.list", "backup.restore", "kits.list", "kits.claim", "mute", "unmute"
        };
        Check("catalog-matches-controller", names.Count == expected.Length && names.SetEquals(expected));
    }

    private static void CooldownRules()
    {
        var cooldowns = new Cooldowns();
        var save = CommandCatalog.Find("save");
        var help = CommandCatalog.Find("help");
        Check("cooldown-initially-free", cooldowns.Remaining("console", save, 1000) == 0);
        cooldowns.Start("console", save, 1000);
        Check("cooldown-running", cooldowns.Remaining("console", save, 1001) == 30, cooldowns.Remaining("console", save, 1001).ToString());
        Check("cooldown-per-actor", cooldowns.Remaining("76561198000000001", save, 1001) == 0);
        Check("cooldown-ends", cooldowns.Remaining("console", save, 31000) == 0);
        cooldowns.Start("console", help, 1000);
        Check("no-cooldown-for-help", cooldowns.Remaining("console", help, 1000) == 0);
    }

    // ---- worker against a scripted transport --------------------------------

    private sealed class Scripted : IBridgeTransport
    {
        public readonly List<string> Requests = new List<string>();
        public readonly List<string> Authorizations = new List<string>();
        public Func<string, string, string, BridgeResponse> Answer;

        public BridgeResponse Send(string method, string url, string authorization, string body, int timeoutMilliseconds)
        {
            lock (Requests)
            {
                Requests.Add(method + " " + url + " " + (body ?? string.Empty));
                Authorizations.Add(authorization);
            }

            return Answer(method, url, body);
        }
    }

    private static BridgeCredential Credential(string controller)
    {
        string reason;
        var json = "{\"schema\":\"heimdall.bridge-credential.v1\",\"controller\":\"" + controller + "\"," +
                   "\"cluster\":\"00000000000000000000000000000001\",\"node\":\"alpha\"," +
                   "\"world\":\"00000000000000000000000000000006\",\"session\":\"00000000000000000000000000000010\"," +
                   "\"sequence\":\"1\",\"credential\":\"" + new string('a', 64) + "\"}";
        var credential = BridgeCredential.Parse(json, out reason);
        if (credential == null)
        {
            throw new InvalidOperationException("credential: " + reason);
        }

        return credential;
    }

    private static CommandJob Job(string actor, string text, string targetSubject)
    {
        ParsedCommand command;
        string error;
        if (!CommandParser.TryParse(text, out command, out error))
        {
            throw new InvalidOperationException(error);
        }

        return new CommandJob
        {
            RequestId = CommandWorker.NewRequestId(),
            Actor = actor,
            ActorSteamId = actor == "console" ? 0 : ulong.Parse(actor, CultureInfo.InvariantCulture),
            Command = command,
            Arguments = command.Args,
            Target = targetSubject,
            TargetSubject = targetSubject
        };
    }

    private static BridgeResponse Ok(string body)
    {
        return new BridgeResponse { Status = 200, Body = body };
    }

    private static CommandVerdict Decide(CommandWorker worker, CommandJob job)
    {
        worker.TrySubmit(job);
        worker.Step(Environment.TickCount);
        CommandVerdict verdict;
        return worker.TryTakeVerdict(out verdict) ? verdict : null;
    }

    private static void WorkerScripted(string scratch)
    {
        var transport = new Scripted();
        transport.Answer = delegate(string method, string url, string body)
        {
            if (url.EndsWith("/v1/commands/bans"))
            {
                return Ok("{\"bans\":[{\"subject\":\"76561198000000077\"}]}");
            }

            if (url.EndsWith("/v1/commands/motd"))
            {
                return Ok("{\"motd\":\"Welcome\"}");
            }

            if (body == null)
            {
                return new BridgeResponse { Status = 404, Body = "{\"error\":\"not-scripted\"}" };
            }

            if (url.EndsWith("/v1/commands/outcome"))
            {
                return body.Contains("\"failed\"") ? new BridgeResponse { Status = 409, Body = "{\"error\":\"not-allowed\"}" } : Ok("{\"outcome\":\"succeeded\",\"replayed\":false}");
            }

            if (url.Contains("/v1/kits/"))
            {
                return new BridgeResponse { Status = 404, Body = "{\"error\":\"not-scripted\"}" };
            }

            var data = Json.Deserialize<Dictionary<string, object>>(body);
            var command = (string)data["command"];
            if (command == "players")
            {
                return new BridgeResponse { Status = 0, Error = "ConnectFailure" };
            }

            if (command == "kick")
            {
                return new BridgeResponse { Status = 403, Body = "{\"error\":\"wrong-node\"}" };
            }

            var allowed = command != "save";
            return Ok("{\"allowed\":" + (allowed ? "true" : "false") + ",\"reason\":\"" + (allowed ? "rank-level" : "rank-too-low") +
                      "\",\"rank\":\"admin\",\"commands\":[\"help\",\"motd\"],\"auditSeq\":\"3\"}");
        };
        var report = Path.Combine(scratch, "scripted-report.ndjson");
        var worker = new CommandWorker(Credential("http://127.0.0.1:27451"), transport, report);

        var help = Decide(worker, Job("console", "!help", null));
        Check("allowed", help != null && help.Allowed && !help.Unavailable && help.Reason == "rank-level" && help.Rank == "admin" &&
                         help.Commands.Length == 2 && help.Commands[1] == "motd");
        Check("bans-refreshed-first-step", worker.IsBanned(76561198000000077UL));
        var first = transport.Requests[0];
        Check("authorize-wire", first.StartsWith("POST http://127.0.0.1:27451/v1/commands/authorize ") &&
                                first.Contains("\"schema\":\"heimdall.command-authorize.v1\"") && first.Contains("\"actor\":\"console\"") &&
                                first.Contains("\"command\":\"help\"") && first.Contains("\"arguments\":[]") && !first.Contains("target"), first);
        Check("bearer", transport.Authorizations[0] == "Bearer " + new string('a', 64));

        var save = Decide(worker, Job("console", "!save", null));
        Check("denied", save != null && !save.Allowed && !save.Unavailable && save.Reason == "rank-too-low");

        var before = transport.Requests.Count;
        var players = Decide(worker, Job("console", "!players", null));
        Check("unreachable-fails-closed", players != null && players.Unavailable && !players.Allowed && players.Error == "controller-unreachable");
        var retries = transport.Requests.GetRange(before, transport.Requests.Count - before);
        Check("retries-send-same-bytes", retries.Count == 3 && retries[0] == retries[1] && retries[1] == retries[2], retries.Count.ToString());

        var kick = Decide(worker, Job("76561198000000001", "!kick Bob", "76561198000000042"));
        Check("refused-fails-closed", kick != null && kick.Unavailable && kick.Error == "controller-wrong-node", kick == null ? null : kick.Error);

        var motd = Decide(worker, Job("console", "!motd", null));
        Check("motd", motd != null && motd.Allowed && motd.Motd == "Welcome");

        before = transport.Requests.Count;
        var ban = Decide(worker, Job("76561198000000001", "!ban 76561198000000042 griefing", "76561198000000042"));
        var banCalls = transport.Requests.GetRange(before, transport.Requests.Count - before);
        Check("ban-committed-before-verdict", ban != null && ban.Allowed && ban.Committed && banCalls.Count == 2 &&
                                             banCalls[0].Contains("/v1/commands/authorize") && banCalls[1].Contains("/v1/commands/outcome") &&
                                             banCalls[1].Contains("\"outcome\":\"succeeded\"") && banCalls[1].Contains(ban.Job.RequestId),
                                             string.Join(" || ", banCalls.ToArray()));
        Check("ban-snapshot-updated", worker.IsBanned(76561198000000042UL));
        var authorizeBody = banCalls[0];
        Check("ban-wire-target", authorizeBody.Contains("\"targetSubject\":\"76561198000000042\"") &&
                                 authorizeBody.Contains("\"arguments\":[\"76561198000000042\",\"griefing\"]"), authorizeBody);

        worker.ReportOutcome(help.Job, false, "x");
        worker.Step(Environment.TickCount);
        Check("outcome-posted", transport.Requests[transport.Requests.Count - 1].Contains("\"outcome\":\"failed\""));

        worker.Step(Environment.TickCount);
        worker.Dispose();
        var events = File.Exists(report) ? File.ReadAllLines(report) : new string[0];
        var decisions = 0;
        foreach (var line in events)
        {
            if (line.Contains("\"event\":\"command-decision\""))
            {
                decisions++;
            }
        }

        Check("report-lines", decisions == 6, decisions.ToString());

        var none = new CommandWorker(null, transport, null);
        var blind = Decide(none, Job("console", "!help", null));
        Check("no-bridge-fails-closed", blind != null && blind.Unavailable && blind.Error == "bridge-unavailable" && !none.HasAuthority);
        none.Dispose();

        for (var i = 0; i < CommandWorker.MaxQueued; i++)
        {
            none.TrySubmit(Job("console", "!help", null));
        }

        Check("queue-bounded", !none.TrySubmit(Job("console", "!help", null)));
    }

    private static void SaveWatchRules(string scratch)
    {
        var transport = new Scripted();
        transport.Answer = delegate { return Ok("{\"outcome\":\"succeeded\",\"bans\":[]}"); };
        var worker = new CommandWorker(Credential("http://127.0.0.1:27451"), transport, null);
        var world = Path.Combine(scratch, "world");
        Directory.CreateDirectory(world);
        var sector = Path.Combine(world, SaveEvidence.SectorFile);
        File.WriteAllText(sector, "<MyObjectBuilder_Sector><EntityId>42</EntityId></MyObjectBuilder_Sector>");
        File.SetLastWriteTimeUtc(sector, DateTime.UtcNow.AddMinutes(-10));
        var job = Job("console", "!save", null);
        var began = DateTime.UtcNow;
        worker.WatchSave(new SaveWatch { Job = job, WorldDirectory = world, SentinelEntity = 42, BeganUtc = began, DeadlineUtc = began.AddMinutes(5) });
        worker.Step(Environment.TickCount);
        Reply reply;
        Check("old-sector-not-durable", !worker.TryTakeReply(out reply));
        File.WriteAllText(sector, "<MyObjectBuilder_Sector><EntityId>42</EntityId></MyObjectBuilder_Sector>");
        worker.EngineSaving = true;
        worker.Step(Environment.TickCount);
        Check("engine-saving-not-durable", !worker.TryTakeReply(out reply));
        worker.EngineSaving = false;
        worker.Step(Environment.TickCount);
        Check("durable", worker.TryTakeReply(out reply) && reply.Text == "World saved and confirmed on disk." && reply.RequestId == job.RequestId);
        var last = transport.Requests[transport.Requests.Count - 1];
        Check("durable-outcome", last.Contains("/v1/commands/outcome") && last.Contains("\"outcome\":\"succeeded\"") && last.Contains("durable;present=1/1"), last);
        worker.Dispose();
    }

    // ---- worker against the real Controller -----------------------------------

    private static string Call(string controller, string token, string method, string path, string body, out int status)
    {
        var request = (HttpWebRequest)WebRequest.Create(controller + path);
        request.Method = method;
        request.Proxy = null;
        request.Headers[HttpRequestHeader.Authorization] = "Bearer " + token;
        if (body != null)
        {
            var bytes = Encoding.UTF8.GetBytes(body);
            request.ContentType = "application/json";
            request.ContentLength = bytes.Length;
            using (var stream = request.GetRequestStream())
            {
                stream.Write(bytes, 0, bytes.Length);
            }
        }

        HttpWebResponse response;
        try
        {
            response = (HttpWebResponse)request.GetResponse();
        }
        catch (WebException error)
        {
            response = (HttpWebResponse)error.Response;
            if (response == null)
            {
                throw;
            }
        }

        using (response)
        using (var reader = new StreamReader(response.GetResponseStream()))
        {
            status = (int)response.StatusCode;
            return reader.ReadToEnd();
        }
    }

    private static void WorkerAgainstController(string controller, string operatorToken, string scratch)
    {
        int status;
        // Same bytes on a 503/504 retry (store busy or past its deadline under heavy disk I/O), as the plugin does.
        var enrollBody = "{\"node\":\"alpha\",\"world\":\"00000000000000000000000000000006\",\"session\":\"" + CommandWorker.NewRequestId() + "\"}";
        var enrollText = Call(controller, operatorToken, "POST", "/v1/nodes/enroll", enrollBody, out status);
        for (var attempt = 0; attempt < 4 && (status == 503 || status == 504); attempt++)
        {
            Thread.Sleep(1000);
            enrollText = Call(controller, operatorToken, "POST", "/v1/nodes/enroll", enrollBody, out status);
        }

        var enrolled = Json.Deserialize<Dictionary<string, object>>(enrollText);
        Check("controller-enroll", status == 200, status.ToString());
        var bridge = new Dictionary<string, object>();
        bridge["schema"] = "heimdall.bridge-credential.v1";
        bridge["controller"] = controller;
        foreach (var key in new[] { "cluster", "node", "world", "session", "sequence", "credential" })
        {
            bridge[key] = Convert.ToString(enrolled[key], CultureInfo.InvariantCulture);
        }

        string reason;
        var credential = BridgeCredential.Parse(Json.Serialize(bridge), out reason);
        Check("controller-bridge-file", credential != null, reason);
        Call(controller, operatorToken, "PUT", "/v1/commands/ranks/lab-console", "{\"base\":\"player\",\"grants\":[\"save\"]}", out status);
        Check("controller-rank", status == 201 || status == 200, status.ToString());
        Call(controller, operatorToken, "PUT", "/v1/commands/subjects/console/rank", "{\"rank\":\"lab-console\"}", out status);
        Check("controller-assign", status == 200, status.ToString());
        Call(controller, operatorToken, "PUT", "/v1/commands/subjects/76561198000000001/rank", "{\"rank\":\"admin\"}", out status);

        var report = Path.Combine(scratch, "controller-report.ndjson");
        var worker = new CommandWorker(credential, new HttpBridgeTransport(), report);
        var help = Decide(worker, Job("console", "!help", null));
        Check("controller-help-allowed", help != null && help.Allowed && help.Rank == "lab-console" && help.Reason == "rank-level" &&
                                        string.Join(",", help.Commands) == "help,motd,players,save,vote,backup.list,backup.restore,kits.list,kits.claim", help == null ? null : help.Reason + " " + string.Join(",", help.Commands));
        var save = Decide(worker, Job("console", "!save", null));
        Check("controller-save-granted", save != null && save.Allowed && save.Reason == "granted");
        var denied = Decide(worker, Job("console", "!ban 76561198000000042 x", "76561198000000042"));
        Check("controller-ban-denied", denied != null && !denied.Allowed && denied.Reason == "rank-too-low" && !denied.Committed);
        var ban = Decide(worker, Job("76561198000000001", "!ban 76561198000000042 griefing", "76561198000000042"));
        Check("controller-ban-committed", ban != null && ban.Allowed && ban.Committed);
        worker.ReportOutcome(help.Job, true, "listed");
        worker.Step(Environment.TickCount);
        WelcomeAgainstController(worker, controller, operatorToken);
        StaffAgainstController(worker, controller, operatorToken);
        worker.Dispose();

        var bans = Call(controller, operatorToken, "GET", "/v1/commands/bans", null, out status);
        Check("controller-ban-persisted", status == 200 && bans.Contains("\"subject\":\"76561198000000042\"") && bans.Contains("\"reason\":\"griefing\""), bans);
        var audit = Json.Deserialize<Dictionary<string, object>>(Call(controller, operatorToken, "GET", "/v1/commands/audit?after=0&limit=500", null, out status));
        var summary = new List<string>();
        foreach (Dictionary<string, object> entry in (System.Collections.ArrayList)audit["entries"])
        {
            if (Convert.ToString(entry["node"]) == "alpha")
            {
                summary.Add(entry["actor"] + ":" + entry["command"] + ":" + entry["decision"] + ":" + Convert.ToString(entry["outcome"]));
            }
        }

        var expected = "console:help:allowed:succeeded|console:save:allowed:pending|console:ban:denied:|76561198000000001:ban:allowed:succeeded";
        Check("controller-audit", string.Join("|", summary.ToArray()) == expected, string.Join("|", summary.ToArray()));
    }

    // ---- slice B --------------------------------------------------------------

    private static CommandSettings Settings(int threshold, int minimum, int duration)
    {
        var settings = new CommandSettings { Loaded = true, ThresholdPercent = threshold, MinimumVoters = minimum, DurationSeconds = duration, CooldownSeconds = 60 };
        return settings;
    }

    private static void VoteRules()
    {
        var settings = Settings(60, 2, 30);
        var votes = new VoteBook();
        var online = new HashSet<ulong> { 1, 2, 3, 4 };
        Check("vote-needed", VoteBook.Needed(settings, 4) == 3 && VoteBook.Needed(settings, 1) == 2 && VoteBook.Needed(Settings(50, 1, 30), 0) == 1);
        Check("vote-start", votes.Start("restart", 1, settings, 0) == null && votes.Active && votes.Yes == 1);
        Check("vote-one-at-a-time", votes.Start("day", 2, settings, 1) != null);
        votes.Cast(2, true);
        Check("vote-open", votes.Evaluate(settings, online, 1000) == VoteState.Open);
        votes.Cast(3, true);
        Check("vote-passes", votes.Evaluate(settings, online, 2000) == VoteState.Passed);
        votes.End(settings, 2000);
        Check("vote-cooldown", votes.Start("restart", 1, settings, 3000) != null && votes.Start("day", 1, settings, 3000) == null);
        votes.Cast(2, false);
        Check("vote-no-counts", votes.Yes == 1 && votes.No == 1);
        // Offline voters do not count, and an expired vote fails.
        votes.Cast(9, true);
        votes.Cast(3, true);
        Check("vote-offline-dropped", votes.Evaluate(settings, online, 4000) == VoteState.Open && votes.Yes == 2);
        Check("vote-expires", votes.Evaluate(settings, online, 3000 + 30000) == VoteState.Failed);
        votes.End(settings, 33000);
        Check("vote-disabled", votes.Start("day", 1, new CommandSettings { VotesEnabled = false }, 40000) != null);
        Check("vote-unknown-kind", votes.Start("weather", 1, settings, 200000) != null);
        Check("cast-without-vote", votes.Cast(1, true) != null);
    }

    private static void AutoRules()
    {
        var schedule = new AutoSchedule();
        var entries = new List<AutoEntry>
        {
            new AutoEntry { Id = "notice", Command = "say", Text = "hi", EverySeconds = 30, OffsetSeconds = 0 },
            new AutoEntry { Id = "save", Command = "save", EverySeconds = 60, OffsetSeconds = 15 }
        };
        Check("auto-first-sight-waits", schedule.Due(entries, 1000).Count == 0);
        Check("auto-same-slot-quiet", schedule.Due(entries, 1019).Count == 0);
        var due = schedule.Due(entries, 1020);
        Check("auto-slot-fires-once", due.Count == 1 && due[0].Id == "notice" && schedule.Due(entries, 1021).Count == 0);
        due = schedule.Due(entries, 1035);
        Check("auto-offset", due.Count == 1 && due[0].Id == "save", due.Count.ToString());
        // A long pause fires once, never a backlog.
        due = schedule.Due(entries, 5000);
        Check("auto-no-backlog", due.Count == 2);
        // A changed entry starts fresh.
        entries[0].EverySeconds = 45;
        Check("auto-changed-entry-waits", schedule.Due(entries, 5001).Count == 0);
    }

    private static void SettingsRules()
    {
        var json = Json.Deserialize<Dictionary<string, object>>(
            "{\"schema\":\"heimdall.command-settings.v1\",\"motd\":\"Hi\",\"votes\":{\"enabled\":true,\"thresholdPercent\":50,\"minimumVoters\":1," +
            "\"durationSeconds\":30,\"cooldownSeconds\":0,\"dayTime\":12.5,\"restartMode\":\"exit\"},\"auto\":{\"enabled\":true,\"entries\":[" +
            "{\"id\":\"a\",\"command\":\"say\",\"text\":\"x\",\"everySeconds\":30,\"offsetSeconds\":0}," +
            "{\"id\":\"b\",\"command\":\"ban\",\"everySeconds\":30,\"offsetSeconds\":0}]},\"join\":{\"motd\":false,\"waitSeconds\":5}}");
        var settings = CommandSettings.Parse(json);
        Check("settings-parse", settings.Loaded && settings.Motd == "Hi" && settings.ThresholdPercent == 50 && settings.MinimumVoters == 1 &&
                                Math.Abs(settings.DayTime - 12.5f) < 0.001 && settings.RestartMode == "exit" && settings.AutoEnabled &&
                                settings.Auto.Count == 1 && !settings.JoinMotd && settings.JoinWaitSeconds == 5);
        Check("settings-missing", !CommandSettings.Parse(null).Loaded && CommandSettings.Parse(null).RestartMode == "request");
    }

    private static void ArchiveRules()
    {
        var requested = new HashSet<long> { 1, 2 };
        Func<bool, string, long[], IDictionary<string, object>> result = delegate(bool verified, string id, long[] ids)
        {
            var data = new Dictionary<string, object>();
            data["verified"] = verified;
            data["archiveId"] = id;
            data["archivedEntityIds"] = ids;
            return data;
        };
        Check("archive-ok", Extensions.ArchiveRefusal(result(true, "a1", new long[] { 2, 1 }), requested) == null);
        Check("archive-unverified", Extensions.ArchiveRefusal(result(false, "a1", new long[] { 1, 2 }), requested) == "archive-unverified");
        Check("archive-missing-member", Extensions.ArchiveRefusal(result(true, "a1", new long[] { 1 }), requested) == "archive-set-mismatch");
        Check("archive-extra-member", Extensions.ArchiveRefusal(result(true, "a1", new long[] { 1, 2, 3 }), requested) == "archive-set-mismatch");
        Check("archive-no-id", Extensions.ArchiveRefusal(result(true, "", new long[] { 1, 2 }), requested) == "archive-no-id");
        Check("archive-null", Extensions.ArchiveRefusal(null, requested) == "archive-no-result");
        var list = new Dictionary<string, object>();
        list["verified"] = true;
        list["archiveId"] = "a2";
        list["archivedEntityIds"] = new System.Collections.ArrayList { 1, 2L };
        Check("archive-json-list", Extensions.ArchiveRefusal(list, requested) == null);
        Check("slots-empty", Extensions.Archiver() == null && Extensions.Handler("backup.list") == null);
        Action<IDictionary<string, object>, Action<IDictionary<string, object>>> fake = delegate { };
        AppDomain.CurrentDomain.SetData(Extensions.HandlerSlotPrefix + "backup.list", fake);
        Check("slot-registered", Extensions.Handler("backup.list") == fake);
        AppDomain.CurrentDomain.SetData(Extensions.HandlerSlotPrefix + "backup.list", null);
    }

    private static void WorkerSliceB(string scratch)
    {
        var transport = new Scripted();
        transport.Answer = delegate(string method, string url, string body)
        {
            if (url.EndsWith("/v1/commands/bans"))
            {
                return Ok("{\"bans\":[]}");
            }

            if (url.EndsWith("/v1/commands/settings"))
            {
                return Ok("{\"motd\":\"Welcome\",\"votes\":{\"thresholdPercent\":70},\"auto\":{\"enabled\":true,\"entries\":[]},\"join\":{\"waitSeconds\":3}}");
            }

            if (url.EndsWith("/v1/commands/outcome"))
            {
                return Ok("{\"outcome\":\"succeeded\",\"replayed\":false}");
            }

            return Ok("{\"allowed\":true,\"reason\":\"rank-level\",\"rank\":\"admin\",\"newRank\":\"moderator\",\"commands\":[]}");
        };
        var inject = Path.Combine(scratch, "inject");
        Directory.CreateDirectory(inject);
        File.WriteAllText(Path.Combine(inject, "01.json"), "{\"kind\":\"chat\",\"author\":\"76561198000000042\",\"text\":\"!help\"}");
        File.WriteAllText(Path.Combine(inject, "02.json"), "not json");
        File.WriteAllText(Path.Combine(inject, "03.txt"), "{}");
        var worker = new CommandWorker(Credential("http://127.0.0.1:27451"), transport, Path.Combine(scratch, "b.ndjson"), inject);
        var promote = Decide(worker, Job("76561198000000001", "!promote 76561198000000042", "76561198000000042"));
        Check("promote-committed", promote != null && promote.Allowed && promote.Committed && promote.NewRank == "moderator");
        var outcomePosted = transport.Requests.Exists(r => r.Contains("/v1/commands/outcome") && r.Contains("promoted-to=moderator"));
        Check("promote-outcome-before-tick", outcomePosted, string.Join(" || ", transport.Requests.ToArray()));
        Check("settings-refreshed", worker.Settings.Loaded && worker.Settings.ThresholdPercent == 70 && worker.Settings.JoinWaitSeconds == 3 &&
                                    worker.Settings.Motd == "Welcome" && worker.Settings.AutoEnabled);
        LabInjection injection;
        Check("inject-read", worker.TryTakeInjection(out injection) && injection.Kind == "chat" && injection.Author == 76561198000000042UL &&
                             injection.Text == "!help" && !worker.TryTakeInjection(out injection));
        Check("inject-files-consumed", File.Exists(Path.Combine(inject, "01.json.done")) && File.Exists(Path.Combine(inject, "02.json.refused")) &&
                                       File.Exists(Path.Combine(inject, "03.txt")));
        var noInject = new CommandWorker(Credential("http://127.0.0.1:27451"), transport, null);
        noInject.Step(Environment.TickCount);
        Check("inject-off-by-default", !noInject.TryTakeInjection(out injection));
        noInject.Dispose();

        // A delete is confirmed only when every grid is absent from the rewritten file.
        var world = Path.Combine(scratch, "world-b");
        Directory.CreateDirectory(world);
        var sector = Path.Combine(world, SaveEvidence.SectorFile);
        var job = Job("76561198000000001", "!grids delete 7", null);
        var began = DateTime.UtcNow;
        worker.WatchSave(new SaveWatch { Job = job, WorldDirectory = world, Entities = new long[] { 7, 8 }, ExpectAbsent = true, BeganUtc = began,
                                         DeadlineUtc = began.AddMinutes(5), DetailPrefix = "deleted=2;archive=a1;", DurableReply = "gone" });
        File.WriteAllText(sector, "<MyObjectBuilder_Sector><EntityId>8</EntityId></MyObjectBuilder_Sector>");
        worker.EngineSaving = false;
        worker.Step(Environment.TickCount);
        Reply reply;
        var contradicted = worker.TryTakeReply(out reply);
        Check("delete-mixed-is-contradicted", contradicted && reply.Text.StartsWith("Save finished but"), contradicted ? reply.Text : "none");
        worker.WatchSave(new SaveWatch { Job = job, WorldDirectory = world, Entities = new long[] { 7, 8 }, ExpectAbsent = true, BeganUtc = began,
                                         DeadlineUtc = began.AddMinutes(5), DetailPrefix = "deleted=2;archive=a1;", DurableReply = "gone", ExitAfter = true });
        File.WriteAllText(sector, "<MyObjectBuilder_Sector><EntityId>9</EntityId></MyObjectBuilder_Sector>");
        worker.Step(Environment.TickCount);
        Check("delete-durable", worker.TryTakeReply(out reply) && reply.Text == "gone");
        var last = transport.Requests[transport.Requests.Count - 1];
        Check("delete-outcome-detail", last.Contains("deleted=2;archive=a1;durable;present=0/2"), last);
        Check("exit-after-durable", worker.ExitRequested);
        worker.Dispose();
    }

    /// <summary>L9-01: a client's chat event must name its own network sender.</summary>
    private static void ChatAuthorChecks()
    {
        const ulong admin = 76561198000000001UL;
        const ulong player = 76561198000000002UL;
        Check("chat-author-own", ChatAuthor.Accepts(true, false, player, player));
        Check("chat-author-forged-admin", !ChatAuthor.Accepts(true, false, player, admin), "a player may not chat as an admin");
        Check("chat-author-forged-console", !ChatAuthor.Accepts(true, false, player, 0), "a player may not chat as the console (0)");
        Check("chat-author-no-sender", !ChatAuthor.Accepts(true, false, 0, 0));
        Check("chat-author-server-raised", ChatAuthor.Accepts(true, true, 0, admin), "a server-raised event has no remote sender");
        Check("chat-author-direct-call", ChatAuthor.Accepts(false, false, 0, admin), "the lab injection calls outside a network event");
    }
}
