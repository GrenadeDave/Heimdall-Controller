using System;
using System.Collections.Generic;
using System.Globalization;
using Heimdall.Native.Commands;
using Heimdall.Native.Destination;

/// <summary>
/// Offline proof for L5-18 (POST-RELEASE §0b): the Welcome page and
/// first-join tutorial, server side. WelcomeRules, WelcomeBook, the worker's
/// reports (scripted transport) and, with --controller, the real Controller.
/// </summary>
internal static partial class CommandsTests
{
    private const string WelcomeAda = "76561198000000001";
    private const string WelcomeBob = "76561198000000002";

    private static void WelcomeChecks(string scratch)
    {
        // ---- rules ----
        Check("welcome-mode-default-first", WelcomeRules.Mode(null) == "first" && WelcomeRules.Mode("") == "first" &&
                                            WelcomeRules.Mode("sometimes") == "first" && WelcomeRules.Mode("every") == "every" && WelcomeRules.Mode("off") == "off");
        Check("welcome-show-rules", WelcomeRules.ShowWelcome("first", true) && !WelcomeRules.ShowWelcome("first", false) &&
                                    WelcomeRules.ShowWelcome("every", false) && WelcomeRules.ShowWelcome("every", true) &&
                                    !WelcomeRules.ShowWelcome("off", true));
        Check("welcome-keen-motd-blank-unless-off", WelcomeRules.BlankKeenMotd("first") && WelcomeRules.BlankKeenMotd("every") && !WelcomeRules.BlankKeenMotd("off"));

        // ---- settings ----
        var parsed = CommandSettings.Parse(Json.Deserialize<Dictionary<string, object>>(
            "{\"motd\":\"Be kind.\",\"join\":{\"motd\":true,\"waitSeconds\":90,\"welcome\":\"every\"}}"));
        Check("welcome-settings-parsed", parsed.JoinWelcome == "every" && parsed.Motd == "Be kind.");
        var older = CommandSettings.Parse(Json.Deserialize<Dictionary<string, object>>("{\"join\":{\"motd\":true,\"waitSeconds\":90}}"));
        Check("welcome-settings-older-controller-is-first", older.JoinWelcome == "first" && new CommandSettings().JoinWelcome == "first");

        // ---- the book: loading, ready, retry, give up ----
        var book = new WelcomeBook();
        Check("welcome-bad-steam-id", book.Snapshot("0", "first", "x", 1) == null && book.Snapshot("abc", "first", "x", 1) == null &&
                                      !book.SetTutorial("0", "done", 1) && !book.SetTutorial(WelcomeAda, "skip", 1));
        book.Joined(WelcomeAda, 1000);
        var loading = book.Snapshot(WelcomeAda, "first", "Be kind.", 1001);
        Check("welcome-loading-shows-nothing", (string)loading["state"] == "loading" && !(bool)loading["showWelcome"] &&
                                               !(bool)loading["offerTutorial"] && (string)loading["motd"] == "Be kind." &&
                                               (string)loading["schema"] == "heimdall.welcome.v1");
        var due = book.Due(1000);
        Check("welcome-join-due", due.Count == 1 && due[0].JoinId != null && due[0].JoinId.Length == 32 && due[0].SteamId == WelcomeAda);
        var joinId = due[0].JoinId;
        book.JoinAnswered(WelcomeAda, joinId, null, false, 1000);
        Check("welcome-unanswered-waits", book.Due(1000 + WelcomeBook.RetryMs - 1).Count == 0);
        var retry = book.Due(1000 + WelcomeBook.RetryMs);
        Check("welcome-retry-keeps-join-id", retry.Count == 1 && retry[0].JoinId == joinId);
        book.JoinAnswered(WelcomeAda, joinId, Answer(true, "new", 900), false, 7000);
        var ready = book.Snapshot(WelcomeAda, "first", "Be kind.", 7001);
        Check("welcome-first-join-ready", (string)ready["state"] == "ready" && (bool)ready["firstJoin"] && (bool)ready["showWelcome"] &&
                                          (bool)ready["offerTutorial"] && (string)ready["tutorial"] == "new" && (long)ready["firstSeenUnixMs"] == 900 &&
                                          book.Due(8000).Count == 0);
        Check("welcome-mode-off-shows-nothing", !(bool)book.Snapshot(WelcomeAda, "off", "", 7002)["showWelcome"]);
        Check("welcome-motd-capped", ((string)book.Snapshot(WelcomeAda, "first", new string('m', 2000), 7003)["motd"]).Length == WelcomeRules.MaxMotdChars);

        // A rejoin: a new report, and a returning player sees the page only in "every".
        book.Joined(WelcomeAda, 10000);
        var rejoin = book.Due(10000);
        Check("welcome-rejoin-new-join-id", rejoin.Count == 1 && rejoin[0].JoinId != joinId);
        book.JoinAnswered(WelcomeAda, joinId, Answer(true, "new", 900), false, 10001);
        Check("welcome-stale-answer-ignored", (string)book.Snapshot(WelcomeAda, "first", "", 10002)["state"] == "loading");
        book.JoinAnswered(WelcomeAda, rejoin[0].JoinId, Answer(false, "new", 900), false, 10003);
        var returning = book.Snapshot(WelcomeAda, "first", "", 10004);
        Check("welcome-returning-player", !(bool)returning["firstJoin"] && !(bool)returning["showWelcome"] && !(bool)returning["offerTutorial"] &&
                                          (bool)book.Snapshot(WelcomeAda, "every", "", 10005)["showWelcome"]);

        // Tutorial flags: sent until answered; a newer change wins; a pending flag survives a join answer.
        Check("welcome-tutorial-queued", book.SetTutorial(WelcomeAda, "never", 11000) && (string)book.Snapshot(WelcomeAda, "first", "", 11001)["tutorial"] == "never");
        var flag = book.Due(11000);
        Check("welcome-tutorial-due", flag.Count == 1 && flag[0].JoinId == null && flag[0].Tutorial == "never");
        book.TutorialAnswered(WelcomeAda, "never", false, false, 11000);
        Check("welcome-tutorial-retry", book.Due(11000).Count == 0 && book.Due(11000 + WelcomeBook.RetryMs).Count == 1);
        book.SetTutorial(WelcomeAda, "done", 12000);
        book.TutorialAnswered(WelcomeAda, "never", true, false, 12001);
        Check("welcome-tutorial-newer-wins", book.Due(12002).Count == 1 && book.Due(12002)[0].Tutorial == "done");
        book.Joined(WelcomeAda, 13000);
        var withFlag = book.Due(13000);
        // L9-13 #15: the flag waits until the Controller has this join.
        Check("welcome-rejoin-holds-flag-until-join", withFlag.Count == 1 && withFlag[0].JoinId != null);
        book.JoinAnswered(WelcomeAda, withFlag[0].JoinId, Answer(false, "new", 900), false, 13001);
        var flagAfterJoin = book.Due(13001);
        Check("welcome-rejoin-keeps-pending-flag", flagAfterJoin.Count == 1 && flagAfterJoin[0].Tutorial == "done");

        Check("welcome-pending-flag-beats-old-answer", (string)book.Snapshot(WelcomeAda, "first", "", 13002)["tutorial"] == "done");
        book.TutorialAnswered(WelcomeAda, "done", true, false, 13003);
        Check("welcome-tutorial-sent", book.Due(13004).Count == 0);

        // No answer for ten minutes: unavailable. Refused: unavailable at once.
        book.Joined(WelcomeBob, 20000);
        Check("welcome-gives-up", book.Due(20000 + WelcomeBook.GiveUpMs + 1).Count == 0 &&
                                  (string)book.Snapshot(WelcomeBob, "first", "", 20000 + WelcomeBook.GiveUpMs + 2)["state"] == "unavailable");
        book.Joined(WelcomeBob, 30000);
        book.JoinAnswered(WelcomeBob, book.Due(30000)[0].JoinId, null, true, 30001);
        Check("welcome-refused-unavailable", (string)book.Snapshot(WelcomeBob, "first", "", 30002)["state"] == "unavailable" &&
                                             !(bool)book.Snapshot(WelcomeBob, "first", "", 30002)["showWelcome"]);
        // L9-13 #15: no flag for a join the Controller never took.
        Check("welcome-unavailable-takes-no-flag", !book.SetTutorial(WelcomeBob, "done", 30003) && book.Due(30004).Count == 0);
        var waiting = new WelcomeBook();
        waiting.Joined(WelcomeAda, 1);
        waiting.SetTutorial(WelcomeAda, "never", 2);
        var waitingDue = waiting.Due(3);
        Check("welcome-flag-waits-for-join", waitingDue.Count == 1 && waitingDue[0].JoinId != null);
        waiting.Due(1 + WelcomeBook.GiveUpMs + 1);
        Check("welcome-give-up-drops-flag", waiting.Due(1 + WelcomeBook.GiveUpMs + 2).Count == 0);

        KeenGuardChecks(scratch);

        // Unknown on this node (plugin reloaded): reported now.
        var fresh = new WelcomeBook();
        Check("welcome-unknown-reported-on-read", (string)fresh.Snapshot(WelcomeBob, "first", "", 1)["state"] == "loading" && fresh.Due(1).Count == 1);

        // ---- the worker against a scripted Controller ----
        var bodies = new List<string>();
        var transport = new Scripted();
        transport.Answer = (method, url, body) =>
        {
            if (url.EndsWith("/v1/welcome/join"))
            {
                bodies.Add("join " + body);
                return Ok("{\"schema\":\"heimdall.welcome.v1\",\"firstJoin\":" + (bodies.Count == 1 ? "true" : "false") +
                          ",\"tutorial\":\"new\",\"firstSeenUnixMs\":5}");
            }

            if (url.Contains("/v1/welcome/players/"))
            {
                bodies.Add(method + " " + url.Substring(url.IndexOf("/v1/", StringComparison.Ordinal)) + " " + body);
                return Ok("{\"tutorial\":\"never\"}");
            }

            return new BridgeResponse { Status = 404, Body = "{\"error\":\"not-scripted\"}" };
        };
        var report = System.IO.Path.Combine(scratch, "welcome.ndjson");
        System.IO.File.Delete(report);
        var worker = new CommandWorker(Credential("http://127.0.0.1:27453"), transport, report);
        worker.WelcomeJoined(ulong.Parse(WelcomeAda, CultureInfo.InvariantCulture));
        worker.Step(Environment.TickCount);
        var first = worker.Welcome.Snapshot(WelcomeAda, "first", "Hi", 1);
        Check("welcome-worker-first-join", bodies.Count == 1 && bodies[0].Contains("\"steamId\":\"" + WelcomeAda + "\"") &&
                                           bodies[0].Contains("\"joinId\":\"") && (bool)first["showWelcome"] && (bool)first["offerTutorial"], string.Join(" | ", bodies.ToArray()));
        Check("welcome-worker-tutorial", worker.WelcomeTutorial(WelcomeAda, "never") && !worker.WelcomeTutorial(WelcomeAda, "later"));
        worker.Step(Environment.TickCount);
        Check("welcome-worker-tutorial-put", bodies.Count == 2 && bodies[1] == "PUT /v1/welcome/players/" + WelcomeAda + "/tutorial {\"state\":\"never\"}",
            string.Join(" | ", bodies.ToArray()));
        worker.Step(Environment.TickCount);
        Check("welcome-worker-nothing-resent", bodies.Count == 2);
        worker.Dispose();
    }

    /// <summary>L5-18b (L9-13 #17): the sidecar and the cfg check that keep Keen's MOTD safe.</summary>
    private static void KeenGuardChecks(string scratch)
    {
        var path = System.IO.Path.Combine(scratch, KeenMotdGuard.FileName);
        System.IO.File.Delete(path);
        var guard = new KeenMotdGuard(path);
        string motd;
        string url;
        long beat;
        Check("keen-guard-nothing-to-recover", !guard.TryRecover(out motd, out url, out beat));
        var text = "Welcome, été!\nRules: be <kind> & \"fair\".";
        Check("keen-guard-hold", guard.Hold(text, "https://example.test/motd", 1700000000000) && System.IO.File.Exists(path) && !System.IO.File.Exists(path + ".tmp"));
        // A crash: a new plugin finds the sidecar.
        var after = new KeenMotdGuard(path);
        Check("keen-guard-recovers-exact-text", after.TryRecover(out motd, out url, out beat) && motd == text && url == "https://example.test/motd" && beat == 1700000000000);
        Check("keen-guard-hold-replaces", after.Hold("second", "", 1700000030000) && after.TryRecover(out motd, out url, out beat) && motd == "second" && url == "" && beat == 1700000030000);
        System.IO.File.WriteAllText(path, KeenMotdGuard.Header + "\n" + System.Convert.ToBase64String(System.Text.Encoding.UTF8.GetBytes("old")) + "\n\n");
        Check("keen-guard-reads-sidecar-without-heartbeat", after.TryRecover(out motd, out url, out beat) && motd == "old" && url == "" && beat == 0);
        after.Release();
        Check("keen-guard-release-deletes", !System.IO.File.Exists(path) && !after.TryRecover(out motd, out url, out beat));
        System.IO.File.WriteAllText(path, "something else\nx\ny\n");
        Check("keen-guard-foreign-file-ignored", !after.TryRecover(out motd, out url, out beat));
        System.IO.File.Delete(path);

        const string blank = "<?xml version=\"1.0\"?><MyConfigDedicated><ServerName>x</ServerName><MessageOfTheDay /><MessageOfTheDayUrl></MessageOfTheDayUrl></MyConfigDedicated>";
        const string kept = "<?xml version=\"1.0\"?><MyConfigDedicated><MessageOfTheDay>Hello</MessageOfTheDay><MessageOfTheDayUrl /></MyConfigDedicated>";
        const string urlOnly = "<MyConfigDedicated><MessageOfTheDay /><MessageOfTheDayUrl>https://x.test</MessageOfTheDayUrl></MyConfigDedicated>";
        Check("keen-cfg-blank-seen", KeenMotdGuard.CfgMotdBlank(blank) == true && KeenMotdGuard.CfgMotdBlank("<MyConfigDedicated />") == true);
        Check("keen-cfg-text-kept", KeenMotdGuard.CfgMotdBlank(kept) == false && KeenMotdGuard.CfgMotdBlank(urlOnly) == false);
        Check("keen-cfg-unreadable-is-unknown", KeenMotdGuard.CfgMotdBlank("not xml") == null && KeenMotdGuard.CfgMotdBlank("") == null &&
                                                KeenMotdGuard.CfgMotdBlank("<!DOCTYPE x [<!ENTITY e SYSTEM \"file:///c:/windows/win.ini\">]><MyConfigDedicated>&e;</MyConfigDedicated>") == null);

        // L0 after L5-18b: only a blank Heimdall caused is undone; the owner's edits stand.
        const string keenBlank = "<?xml version=\"1.0\"?>\r\n<MyConfigDedicated>\r\n  <ServerName>x</ServerName>\r\n  <MessageOfTheDay />\r\n  <MessageOfTheDayUrl />\r\n</MyConfigDedicated>";
        const string handBlank = "<?xml version=\"1.0\"?>\r\n<MyConfigDedicated>\r\n  <ServerName>x</ServerName>\r\n  <MessageOfTheDay></MessageOfTheDay>\r\n  <MessageOfTheDayUrl />\r\n</MyConfigDedicated>";
        const string newText = "<MyConfigDedicated><MessageOfTheDay>New rules\r\nline 2</MessageOfTheDay><MessageOfTheDayUrl /></MyConfigDedicated>";
        Check("keen-judge-keen-save-of-blank-memory-is-heimdalls",
            KeenMotdGuard.Judge(keenBlank, keenBlank, "Hello", "") == KeenCfgVerdict.HeimdallBlank &&
            KeenMotdGuard.Judge(keenBlank, "﻿" + keenBlank.Replace("\r\n", "\n") + "\r\n", "Hello", "") == KeenCfgVerdict.HeimdallBlank);
        Check("keen-judge-owner-blank-stands", KeenMotdGuard.Judge(handBlank, keenBlank, "Hello", "") == KeenCfgVerdict.OwnerBlank);
        Check("keen-judge-unsure-blank-is-protected", KeenMotdGuard.Judge(handBlank, null, "Hello", "") == KeenCfgVerdict.HeimdallBlank);
        Check("keen-judge-owner-new-text-is-held",
            KeenMotdGuard.Judge(newText, null, "Hello", "") == KeenCfgVerdict.OwnerText &&
            KeenMotdGuard.Judge(urlOnly, null, "", "") == KeenCfgVerdict.OwnerText);
        Check("keen-judge-held-text-unchanged",
            KeenMotdGuard.Judge(kept, null, "Hello", "") == KeenCfgVerdict.Unchanged &&
            KeenMotdGuard.Judge(newText, null, "New rules\nline 2", "") == KeenCfgVerdict.Unchanged &&
            KeenMotdGuard.Judge(keenBlank, keenBlank, "", "") == KeenCfgVerdict.Unchanged);
        Check("keen-judge-unreadable-does-nothing",
            KeenMotdGuard.Judge("not xml", keenBlank, "Hello", "") == KeenCfgVerdict.Unknown &&
            KeenMotdGuard.Judge("", "", "Hello", "") == KeenCfgVerdict.Unknown);
        Check("keen-recover-blank-before-heartbeat-is-heimdalls",
            KeenMotdGuard.BlankIsOurs(1000, 1000) && KeenMotdGuard.BlankIsOurs(1000 + KeenMotdGuard.BeatSlackMs, 1000) &&
            KeenMotdGuard.BlankIsOurs(999999999, 0));
        Check("keen-recover-blank-after-crash-is-owners", !KeenMotdGuard.BlankIsOurs(1001 + KeenMotdGuard.BeatSlackMs, 1000));
    }

    private static Dictionary<string, object> Answer(bool firstJoin, string tutorial, long firstSeen)
    {
        var answer = new Dictionary<string, object>();
        answer["firstJoin"] = firstJoin;
        answer["tutorial"] = tutorial;
        answer["firstSeenUnixMs"] = firstSeen;
        return answer;
    }

    /// <summary>With --controller: the same worker against the real routes (welcome.db beside authority.db).</summary>
    private static void WelcomeAgainstController(CommandWorker worker, string controller, string operatorToken)
    {
        int status;
        // A fresh Steam ID per run: the lab database is new each run, but stay independent of that.
        var steam = "7656119" + (DateTime.UtcNow.Ticks % 10000000000L).ToString("0000000000", CultureInfo.InvariantCulture);
        worker.WelcomeJoined(ulong.Parse(steam, CultureInfo.InvariantCulture));
        worker.Step(Environment.TickCount);
        var first = worker.Welcome.Snapshot(steam, "first", "", 1);
        Check("controller-welcome-first-join", (string)first["state"] == "ready" && (bool)first["firstJoin"] && (bool)first["showWelcome"],
            Json.Serialize(first));
        worker.WelcomeJoined(ulong.Parse(steam, CultureInfo.InvariantCulture));
        worker.Step(Environment.TickCount);
        var second = worker.Welcome.Snapshot(steam, "first", "", 2);
        Check("controller-welcome-second-join", (string)second["state"] == "ready" && !(bool)second["firstJoin"] && !(bool)second["showWelcome"],
            Json.Serialize(second));
        worker.WelcomeTutorial(steam, "never");
        worker.Step(Environment.TickCount);
        var row = Call(controller, operatorToken, "GET", "/v1/welcome/players/" + steam, null, out status);
        Check("controller-welcome-row", status == 200 && row.Contains("\"tutorial\":\"never\"") && row.Contains("\"joins\":2") &&
                                        row.Contains("\"firstNode\":\"alpha\""), status + " " + row);
        Call(controller, operatorToken, "PUT", "/v1/commands/settings/join", "{\"motd\":true,\"waitSeconds\":90,\"welcome\":\"every\"}", out status);
        Check("controller-welcome-setting-every", status == 200, status.ToString(CultureInfo.InvariantCulture));
        Call(controller, operatorToken, "PUT", "/v1/commands/settings/join", "{\"welcome\":\"sometimes\"}", out status);
        Check("controller-welcome-setting-checked", status == 400, status.ToString(CultureInfo.InvariantCulture));
        Call(controller, operatorToken, "POST", "/v1/welcome/join", "{\"steamId\":\"" + steam + "\",\"joinId\":\"" + CommandWorker.NewRequestId() + "\"}", out status);
        Check("controller-welcome-join-node-only", status == 403, status.ToString(CultureInfo.InvariantCulture));
        // L9-13 #15: no flag (and no row) before a join; no leading-zero Steam IDs.
        var stranger = "7656119" + ((DateTime.UtcNow.Ticks + 1) % 10000000000L).ToString("0000000000", CultureInfo.InvariantCulture);
        var refused = Call(controller, operatorToken, "PUT", "/v1/welcome/players/" + stranger + "/tutorial", "{\"state\":\"done\"}", out status);
        Check("controller-welcome-flag-needs-join", status == 404 && refused.Contains("unknown-player"), status + " " + refused);
        Call(controller, operatorToken, "GET", "/v1/welcome/players/0" + steam, null, out status);
        Check("controller-welcome-leading-zero-refused", status == 400, status.ToString(CultureInfo.InvariantCulture));
        Call(controller, operatorToken, "DELETE", "/v1/welcome/players/" + steam, null, out status);
        Check("controller-welcome-forget", status == 200, status.ToString(CultureInfo.InvariantCulture));
        worker.WelcomeJoined(ulong.Parse(steam, CultureInfo.InvariantCulture));
        worker.Step(Environment.TickCount);
        Check("controller-welcome-forgotten-is-first-again", (bool)worker.Welcome.Snapshot(steam, "first", "", 3)["firstJoin"]);
    }
}
